//! Values of Java, C# and Kotlin that are no path of names and calls: `open ? row : other`,
//! `row ?? new Row()`, `(Row) value`, `new[] { row }`, `(row, page)`, `if (open) row else other`.
//! `crate::resolve::flow` follows the paths inside of them.

use super::chains::{closing, indexed_steps};
use super::flow::{Place, element, known};
use super::{Imports, Index};
use crate::domain::facts::Ref;
use crate::domain::type_text::{list, parts};

/// Characters of an expression that is read, and branches of one.
const LONGEST: usize = 400;
const BRANCHES: usize = 8;

/// The first place outside of brackets and texts where `is` holds for the rest.
fn sign(text: &str, is: impl Fn(&str) -> bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if is(&text[at..]) {
            return Some(at);
        }
        at += match bytes[at] {
            open @ (b'(' | b'[' | b'{') => {
                let close = match open {
                    b'(' => b')',
                    b'[' => b']',
                    _ => b'}',
                };
                closing(bytes, at, open, close)? + 1 - at
            }
            quote @ (b'"' | b'\'') => {
                let mut end = at + 1;
                while end < bytes.len() && bytes[end] != quote {
                    end += 1 + usize::from(bytes[end] == b'\\');
                }
                end + 1 - at
            }
            _ => text[at..].chars().next().map_or(1, char::len_utf8),
        };
    }
    None
}

/// Whether a text can be one that this module reads: a path is told apart at a glance.
pub(super) fn is_one(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with(['(', '['])
        || ["new", "if", "when", "switch", "try", "await"]
            .iter()
            .any(|word| {
                text.strip_prefix(word)
                    .is_some_and(|rest| rest.starts_with([' ', '(', '[', '{']))
            })
        || text.contains(" ? ")
        || text.contains("??")
        || text.contains("?:")
        || [" as ", " as? ", " to ", " with ", " switch ", " + ", " - "]
            .iter()
            .any(|word| text.contains(word))
}

/// `row` and `other` of `open ? row : other`.
fn conditional(text: &str) -> Option<[&str; 2]> {
    let asked = |rest: &str| rest.starts_with('?') && !rest[1..].starts_with(['.', '?', ':', '[']);
    let first = sign(text, asked)?;
    let behind = &text[first + 1..];
    let depth = std::cell::Cell::new(0_usize);
    let colon = sign(behind, |rest| {
        if asked(rest) {
            depth.set(depth.get() + 1);
        }
        if !rest.starts_with(':') || rest.starts_with("::") {
            return false;
        }
        if depth.get() == 0 {
            return true;
        }
        depth.set(depth.get() - 1);
        false
    })?;
    Some([&behind[..colon], &behind[colon + 1..]])
}

/// What stands on both sides of `??` or `?:`.
fn fallback(text: &str) -> Option<[&str; 2]> {
    let at = sign(text, |rest| {
        rest.starts_with("??") || rest.starts_with("?:") && !rest.starts_with("?::")
    })?;
    Some([&text[..at], &text[at + 2..]])
}

/// The only expression of `{ row }`, or the text itself.
fn unblocked(text: &str) -> &str {
    let text = text.trim();
    let inner = text
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'));
    inner.map_or(text, |inner| inner.trim().trim_end_matches(';'))
}

/// The values of the arms of `when`, `switch` and `switch { .. }` of C#.
fn arms(text: &str) -> Option<Vec<&str>> {
    let open = sign(text, |rest| rest.starts_with('{'))?;
    let body = text[open..].strip_prefix('{')?;
    let body = &body[..closing(text.as_bytes(), open, b'{', b'}')? - open - 1];
    let head = text[..open].trim_end();
    if head.ends_with("switch") {
        let arms = list(body).into_iter();
        return Some(
            arms.filter_map(|arm| Some(&arm[sign(arm, |rest| rest.starts_with("=>"))? + 2..]))
                .take(BRANCHES)
                .collect(),
        );
    }
    let mut found = Vec::new();
    let mut rest = body;
    while let Some(arrow) = sign(rest, |rest| rest.starts_with("->")) {
        rest = &rest[arrow + 2..];
        let next = sign(rest, |rest| rest.starts_with("->")).unwrap_or(rest.len());
        let value = &rest[..next];
        // Java ends an arm with `;`, Kotlin with its line: the condition of the next arm follows.
        let value = match sign(value, |rest| rest.starts_with(';')) {
            Some(end) => &value[..end],
            None if next < rest.len() => value.trim_end().rsplit_once(' ').map_or("", |it| it.0),
            None => value,
        };
        found.push(unblocked(value));
        if found.len() == BRANCHES {
            break;
        }
    }
    Some(found)
}

/// Whether a text in brackets in front of a value is a type: `(Row) value`.
fn is_type(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
        && text.chars().all(|ch| {
            ch.is_alphanumeric()
                || matches!(ch, '_' | '.' | '<' | '>' | ',' | ' ' | '[' | ']' | '?')
        })
}

impl Index<'_> {
    /// The value of an expression, a path or not.
    fn flow_any(&self, place: (u32, &Imports, &Ref), text: &str, stands: Place) -> Option<String> {
        let (file, imports, reference) = place;
        self.flow_steps(file, imports, reference, text.trim(), stands)
    }

    /// What several branches agree on: the type above the others.
    fn flow_either(
        &self,
        place: (u32, &Imports, &Ref),
        branches: &[&str],
        stands: Place,
    ) -> Option<String> {
        let mut found: Option<String> = None;
        for branch in branches {
            let branch = unblocked(branch);
            if matches!(branch, "null" | "default") || branch.starts_with("throw ") {
                continue;
            }
            let Some(value) = self.flow_any(place, branch, stands) else {
                continue;
            };
            found = match found {
                None => Some(value),
                Some(known) if known == value => Some(known),
                Some(known) if self.flow_above(&value).contains(&known) => Some(known),
                Some(known) if self.flow_above(&known).contains(&value) => Some(value),
                Some(_) => return None,
            };
        }
        found
    }

    /// The value of a text for which [`is_one`] holds; `None` also for a path in its brackets.
    pub(super) fn flow_expression(
        &self,
        place: (u32, &Imports, &Ref),
        text: &str,
        stands: Place,
    ) -> Option<String> {
        let _guard = super::DepthGuard::enter()?;
        let text = text.trim();
        if text.len() > LONGEST {
            return None;
        }
        let (file, _, reference) = place;
        let kotlin = self.is_kotlin(file);
        let typed =
            |written: &str| self.flow_type((file, reference.scope), written.trim(), &Vec::new(), 0);
        let begins = |word: &str| {
            text.strip_prefix(word)
                .is_some_and(|rest| rest.starts_with([' ', '(', '{']))
        };
        if kotlin && begins("if") {
            let open = text.find('(')?;
            let rest = &text[closing(text.as_bytes(), open, b'(', b')')? + 1..];
            let other = sign(rest, |rest| rest.starts_with("else"))?;
            return self.flow_either(place, &[&rest[..other], &rest[other + 4..]], stands);
        }
        if kotlin && begins("try") {
            let open = text.find('{')?;
            let close = closing(text.as_bytes(), open, b'{', b'}')?;
            return self.flow_either(place, &[&text[open..=close]], stands);
        }
        if kotlin && begins("when") || !kotlin && begins("switch") {
            return self.flow_either(place, &arms(text)?, stands);
        }
        if let Some(branches) = fallback(text) {
            return self.flow_either(place, &branches, stands);
        }
        if !kotlin && let Some(branches) = conditional(text) {
            return self.flow_either(place, &branches, stands);
        }
        for word in [" as? ", " as ", " to ", " with ", " switch ", " + ", " - "] {
            let Some(at) = sign(text, |rest| rest.starts_with(word)) else {
                continue;
            };
            let (left, right) = (&text[..at], &text[at + word.len()..]);
            return match word {
                " as? " | " as " => typed(right),
                " to " if kotlin => {
                    let one = self.flow_any(place, left, stands);
                    let other = self.flow_any(place, right, stands);
                    let any = |value: Option<String>| value.unwrap_or_else(|| "?".to_owned());
                    Some(format!("Pair<{},{}>", any(one), any(other)))
                }
                // `row + other` of a class with `operator fun plus`
                " + " | " - " if kotlin => {
                    let value = self.flow_any(place, left, stands)?;
                    let name = if word == " + " { "plus" } else { "minus" };
                    self.flow_call(place, &value, name, "")
                }
                " with " if !kotlin => self.flow_any(place, left, stands),
                " switch " if !kotlin => self.flow_either(place, &arms(text)?, stands),
                _ => None,
            };
        }
        if let Some(waits) = text.strip_prefix("await ") {
            return super::flow::waited(self.flow_any(place, waits, stands)?);
        }
        if let Some(made) = text.strip_prefix("new") {
            return self.flow_made(place, made.trim_start(), stands);
        }
        if text.starts_with('[') {
            let close = closing(text.as_bytes(), 0, b'[', b']')?;
            let items = list(&text[1..close]);
            let one = self.flow_either(place, &items, stands)?;
            return self.flow_behind(place, format!("{one}[]"), &text[close + 1..], stands);
        }
        if !text.starts_with('(') {
            return None;
        }
        let close = closing(text.as_bytes(), 0, b'(', b')')?;
        let (inner, rest) = (text[1..close].trim(), text[close + 1..].trim_start());
        let cast = is_type(inner)
            && rest.starts_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '(' | '"'));
        if cast && !kotlin {
            return typed(inner);
        }
        let items = list(inner);
        if items.len() > 1 {
            // `(row, page: other)` of C#
            let parts: Vec<String> = items
                .into_iter()
                .map(|item| {
                    let named = sign(item, |rest| {
                        rest.starts_with(':') && !rest.starts_with("::")
                    })
                    .filter(|&at| is_type(&item[..at]));
                    let (name, value) = match named {
                        Some(at) => (item[..at].trim(), &item[at + 1..]),
                        // `(row, page)` names its parts like the variables.
                        None if is_type(item) && !item.contains(['.', '<']) => (item, item),
                        None => ("", item),
                    };
                    let value = self.flow_any(place, value, stands);
                    let value = value.unwrap_or_else(|| "?".to_owned());
                    if name.is_empty() {
                        value
                    } else {
                        format!("{name}={value}")
                    }
                })
                .collect();
            return self.flow_behind(place, format!("({})", parts.join(",")), rest, stands);
        }
        let value = self.flow_any(place, inner, stands)?;
        self.flow_behind(place, value, rest, stands)
    }

    /// `Row(1) { .. }.page` behind `new`.
    fn flow_made(&self, place: (u32, &Imports, &Ref), made: &str, stands: Place) -> Option<String> {
        let (file, _, reference) = place;
        let bytes = made.as_bytes();
        let open = sign(made, |rest| rest.starts_with(['(', '{', '[']))?;
        let written = made[..open].trim_end();
        let typed =
            |written: &str| self.flow_type((file, reference.scope), written, &Vec::new(), 0);
        if bytes[open] == b'[' {
            // `new Row[2]`, `new Row[] { row }`, `new[] { row }`
            let mut end = closing(bytes, open, b'[', b']')? + 1;
            let mut arrays = "[]".to_owned();
            while bytes.get(end) == Some(&b'[') && !written.is_empty() {
                end = closing(bytes, end, b'[', b']')? + 1;
                arrays.push_str("[]");
            }
            let mut rest = made[end..].trim_start();
            let mut one = (!written.is_empty()).then(|| typed(written)).flatten();
            if rest.starts_with('{') {
                let close = closing(rest.as_bytes(), 0, b'{', b'}')?;
                if one.is_none() {
                    one = self.flow_either(place, &list(&rest[1..close]), stands);
                }
                rest = &rest[close + 1..];
            }
            return self.flow_behind(place, one? + &arrays, rest, stands);
        }
        let mut end = open;
        if bytes[open] == b'(' {
            end = closing(bytes, open, b'(', b')')? + 1;
        }
        let given = made.get(open + 1..end.saturating_sub(1)).unwrap_or("");
        let behind = made[end..].trim_start();
        let rest = if behind.starts_with('{') {
            &behind[closing(behind.as_bytes(), 0, b'{', b'}')? + 1..]
        } else {
            behind
        };
        let value = match written.strip_suffix("<>") {
            Some(open) => self.flow_diamond(place, open, given, stands)?,
            None => typed(written)?,
        };
        self.flow_behind(place, value, rest, stands)
    }

    /// `new Pair<>(row, page)`: the arguments tell the types of a record.
    fn flow_diamond(
        &self,
        place: (u32, &Imports, &Ref),
        written: &str,
        given: &str,
        stands: Place,
    ) -> Option<String> {
        let (file, _, reference) = place;
        let value = self.flow_type((file, reference.scope), written, &Vec::new(), 0)?;
        let Some(class) = super::flow::class_of(&value) else {
            return Some(value);
        };
        let record = &self.symbols[class as usize];
        let names = self.flow_variables(class);
        let header = self.header(class);
        let Some(parameters) = super::overloads::parameter_list(header, &record.name, false) else {
            return Some(value);
        };
        let mut found = Vec::new();
        for (parameter, argument) in parameters.iter().zip(list(given)) {
            if let Some(value) = self.flow_any(place, argument, stands) {
                let written = super::overloads::written_type(parameter, false);
                self.flow_unify(record.file, written, &value, &names, &mut found);
            }
        }
        let arguments: Vec<String> = names
            .iter()
            .map(|name| {
                let value = found.iter().find(|(known, _)| known == name);
                value.map_or_else(|| "?".to_owned(), |(_, value)| value.clone())
            })
            .collect();
        Some(format!("{value}<{}>", arguments.join(",")))
    }

    /// The value of the steps behind a value: `.page`, `[0].open()`.
    fn flow_behind(
        &self,
        place: (u32, &Imports, &Ref),
        value: String,
        rest: &str,
        stands: Place,
    ) -> Option<String> {
        let rest = rest.trim();
        if rest.is_empty() || matches!(rest, "!" | "!!") {
            return Some(value);
        }
        let text = format!("_{}", rest.replace("[]", "[0]"));
        let steps = indexed_steps(&text)?;
        self.flow_rest(place, value, &steps[1..], stands)
    }

    /// What a loop over `(from row in rows where .. select row.page)` of C# gives.
    pub(super) fn flow_query(
        &self,
        place: (u32, &Imports, &Ref),
        text: &str,
        stands: Place,
    ) -> Option<String> {
        let rest = text.trim().strip_prefix("from ")?;
        let (name, rest) = rest.split_once(" in ")?;
        let end = sign(rest, |rest| {
            [
                " where ",
                " orderby ",
                " select ",
                " let ",
                " from ",
                " join ",
                " group ",
            ]
            .iter()
            .any(|word| rest.starts_with(word))
        })?;
        let source = &rest[..end];
        let select = sign(rest, |rest| rest.starts_with(" select "))?;
        let gives = rest[select + " select ".len()..].trim();
        let steps = gives.strip_prefix(name.trim())?;
        if steps.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_') {
            return None;
        }
        let list = self.flow_any(place, source, stands)?;
        let one = self
            .flow_above(&list)
            .iter()
            .find_map(|above| element(above))?;
        let given = self.flow_behind(place, one, steps, stands)?;
        known(&given).map(|given| format!("IEnumerable<{given}>"))
    }

    /// The bound of a type parameter of C# that has the method: `where T : Row, new()`.
    pub(super) fn flow_where(
        &self,
        (file, scope): (u32, Option<u32>),
        value: &str,
        name: &str,
    ) -> Option<String> {
        let facts = self.facts(file)?;
        let mut current = scope;
        while let Some(local) = current {
            let header = self.header(self.base[file as usize] + local);
            let clauses = header.split(" where ").skip(1);
            let bounds = clauses
                .filter_map(|clause| clause.split_once(':'))
                .find(|(parameter, _)| parameter.trim() == value)
                .map(|(_, bounds)| list(bounds));
            if let Some(bounds) = bounds {
                return bounds.into_iter().find_map(|bound| {
                    let bound = self.flow_type((file, scope), bound, &Vec::new(), 0)?;
                    self.flow_members(&bound, name).is_some().then_some(bound)
                });
            }
            current = facts.symbols.get(local as usize)?.parent;
        }
        None
    }
}

/// What calling a functional type of Java gives: `work.apply(row)` of a `Function<Row, Page>`.
pub(super) fn applied(value: &str, name: &str) -> Option<String> {
    let (head, arguments) = parts(value);
    let gives = match name {
        "apply" => matches!(
            head,
            "Function"
                | "BiFunction"
                | "UnaryOperator"
                | "BinaryOperator"
                | "IntFunction"
                | "LongFunction"
        ),
        "get" => matches!(head, "Supplier" | "Future" | "CompletableFuture"),
        "call" => head == "Callable",
        "Invoke" => head == "Func",
        _ => false,
    };
    gives.then(|| known(arguments.last()?)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_are_taken_apart() {
        for (text, expected) in [
            ("a ? b : c", Some(["b", "c"])),
            ("a?.b ? c.d(e ? f : g) : h", Some(["c.d(e ? f : g)", "h"])),
            ("a ? b ? c : d : e", Some(["b ? c : d", "e"])),
            ("a ? \"?:\" : b::c", Some(["\"?:\"", "b::c"])),
            ("a?.b", None),
            ("a ?? b", None),
        ] {
            let found = conditional(text).map(|parts| parts.map(str::trim));
            assert_eq!(found, expected, "{text}");
        }
        assert_eq!(
            fallback("a?.b ?? c").map(|parts| parts.map(str::trim)),
            Some(["a?.b", "c"])
        );
        assert_eq!(
            fallback("a?.b ?: c()").map(|parts| parts.map(str::trim)),
            Some(["a?.b", "c()"])
        );
    }

    #[test]
    fn arms_give_their_values() {
        let trimmed = |text: &str| {
            arms(text).map(|arms| arms.iter().map(|arm| arm.trim().to_owned()).collect())
        };
        let of = |parts: &[&str]| {
            Some(
                parts
                    .iter()
                    .map(|&part| part.to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            trimmed("a switch { B => c, D { E: 1 } => f(g, h), _ => null }"),
            of(&["c", "f(g, h)", "null"])
        );
        assert_eq!(
            trimmed("switch (a) { case B -> c; case D -> { e } default -> f; }"),
            of(&["c", "e", "f"])
        );
        assert_eq!(
            trimmed("when (a) { B -> c() is D -> e.f else -> g }"),
            of(&["c() is", "e.f", "g"])
        );
    }

    #[test]
    fn cut_expressions_end() {
        let text =
            "(a as B?)?.c[0] ?: if (d) new E<F>(g ? h : i) { J = \"k\" } else when { l -> m }";
        for end in 0..text.len() {
            for part in [&text[..end], &text[end..]] {
                let _ = (is_one(part), conditional(part), fallback(part), arms(part));
            }
        }
    }
}
