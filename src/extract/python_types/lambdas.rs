//! What the parameters of a lambda take: the items of the list it is used for, or what the
//! function says that gets it.

use super::Reader;
use std::ops::Range;

impl Reader<'_, '_> {
    /// The values of the parameters of the `lambda` at `at`, in the statement `range`.
    pub(super) fn lambda_takes(
        &self,
        at: usize,
        range: &Range<usize>,
        count: usize,
    ) -> Vec<String> {
        let open = self.inside[at];
        if open == usize::MAX || open < range.start {
            return self.annotated_lambda(at, range);
        }
        if self.word(open) != "(" {
            return Vec::new();
        }
        let arguments = self.parts(open + 1..self.mates[open], ",");
        let Some(place) = arguments.iter().position(|part| part.contains(&at)) else {
            return Vec::new();
        };
        let keyword = (self.word(at - 1) == "=").then(|| self.word(at.saturating_sub(2)));
        if keyword.is_none() && arguments[place].start != at {
            return Vec::new();
        }
        let callee = self.callee(open);
        if callee.is_empty() {
            return Vec::new();
        }
        let item = |place: usize| -> Option<String> {
            let part = arguments.get(place)?.clone();
            Some(self.item(&self.value(part), false))
        };
        let function = self.word(open - 1);
        let is_member = self.word(open.saturating_sub(2)) == ".";
        let items: Option<Vec<String>> = match (function, keyword) {
            ("sorted" | "min" | "max" | "groupby", Some("key")) => item(0).map(|item| vec![item]),
            ("nlargest" | "nsmallest", Some("key")) => item(1).map(|item| vec![item]),
            ("groupby", None) if place == 1 => item(0).map(|item| vec![item]),
            ("sort", Some("key")) if is_member => {
                let rows = self.value(callee.start..callee.end - 2);
                Some(vec![self.item(&rows, false)])
            }
            ("filter" | "takewhile" | "dropwhile" | "filterfalse", None) if place == 0 => {
                item(1).map(|item| vec![item])
            }
            ("reduce", None) if place == 0 => item(1).map(|item| vec![item.clone(), item]),
            ("map", None) if place == 0 => (1..=count).map(item).collect(),
            _ => None,
        };
        if let Some(items) = items {
            return items;
        }
        let callee = self.value(callee);
        let mark = match keyword {
            Some(name) => format!("k{name}"),
            None => format!("c{place}"),
        };
        (0..count)
            .map(|parameter| format!("{}!{mark}_{parameter}", super::grouped(&callee)))
            .collect()
    }

    /// `work: Callable[[Row], int] = lambda row: ..`.
    fn annotated_lambda(&self, at: usize, range: &Range<usize>) -> Vec<String> {
        let head = range.start..at;
        let Some(open) = head
            .clone()
            .find(|&at| self.word(at) == "Callable" && self.word(at + 1) == "[")
            .map(|at| at + 2)
            .filter(|&open| self.word(open) == "[")
        else {
            return Vec::new();
        };
        self.parts(open + 1..self.mates[open], ",")
            .into_iter()
            .map(|part| {
                self.annotated(part).map_or_else(
                    || super::UNKNOWN.to_owned(),
                    |written| format!("<{written}>"),
                )
            })
            .collect()
    }

    /// The expression in front of the bracket of a call.
    fn callee(&self, open: usize) -> Range<usize> {
        let mut start = open;
        while start > 0 {
            let before = start - 1;
            if matches!(self.word(before), ")" | "]") {
                let first = self.mates[before];
                if first >= before {
                    break;
                }
                start = first;
            } else if self.is_name(before)
                && !matches!(
                    self.word(before),
                    "in" | "not"
                        | "and"
                        | "or"
                        | "return"
                        | "await"
                        | "yield"
                        | "if"
                        | "else"
                        | "lambda"
                        | "is"
                        | "for"
                        | "print"
                )
            {
                start = before;
                if self.word(before.saturating_sub(1)) != "." || before == 0 {
                    break;
                }
                start -= 1;
            } else {
                break;
            }
        }
        start..open
    }
}
