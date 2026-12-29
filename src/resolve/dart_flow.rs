//! Dart in the values of `flow.rs`: function types and parameter lists as Dart writes them, and
//! what its collections and futures give.

use super::flow::known;
use crate::domain::type_text::{list as split_list, parts};

/// A parameter of a function of Dart.
#[derive(Debug, PartialEq)]
pub(super) struct Parameter<'t> {
    /// `Row Function(int)`; nothing for `this.row`, whose type the field states.
    pub written: &'t str,
    pub name: &'t str,
    /// Whether a call names it: `{Row? row}`.
    pub named: bool,
}

/// The parameters behind the name of a function: `(int a, {required Row row, this.onTap})`.
pub(super) fn parameters<'t>(signature: &'t str, name: &str) -> Option<Vec<Parameter<'t>>> {
    let open = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '<']))?;
    let open = open + signature[open..].find('(')?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    Some(listed(&signature[open + 1..close]))
}

/// The parameters of a list without its brackets.
fn listed(list: &str) -> Vec<Parameter<'_>> {
    let mut found = Vec::new();
    for part in split_list(list) {
        let part = part.trim();
        let inner = part
            .strip_prefix('{')
            .map(|rest| (rest.trim_end().trim_end_matches('}'), true))
            .or_else(|| {
                let rest = part.strip_prefix('[')?;
                Some((rest.trim_end().trim_end_matches(']'), false))
            });
        match inner {
            Some((inner, named)) => found.extend(
                split_list(inner)
                    .into_iter()
                    .filter_map(|part| parameter(part, named)),
            ),
            None => found.extend(parameter(part, false)),
        }
    }
    found
}

fn parameter(text: &str, named: bool) -> Option<Parameter<'_>> {
    let mut text = text.trim();
    let end = default_at(text).unwrap_or(text.len());
    text = text[..end].trim();
    loop {
        let rest = ["required ", "covariant ", "final ", "@override "]
            .iter()
            .find_map(|word| text.strip_prefix(word));
        match rest {
            Some(rest) => text = rest.trim_start(),
            None => break,
        }
    }
    let word = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$');
    let start = text.trim_end_matches(word).len();
    let name = &text[start..];
    // `Row` alone, `void run(Row row)`
    if name.is_empty() {
        return Some(Parameter {
            written: text,
            name: "",
            named,
        });
    }
    let written = text[..start].trim_end();
    let field = written.strip_suffix('.').map(str::trim_end);
    let written = match field {
        Some(before) => before
            .strip_suffix("this")
            .or_else(|| before.strip_suffix("super"))?
            .trim_end(),
        // The type of a function type has no name: `Row Function(int)` ends otherwise, `int` too.
        None if written.is_empty() => {
            return Some(Parameter {
                written: name,
                name: "",
                named,
            });
        }
        None => written,
    };
    Some(Parameter {
        written,
        name,
        named,
    })
}

/// Where the default value of a parameter starts.
fn default_at(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => depth = depth.saturating_sub(1),
            b'=' if depth == 0 => return Some(at),
            _ => {}
        }
    }
    None
}

/// `K` and `V` of `class Rows<K extends Key, V>` and `V find<K extends Key, V>(K key)`.
pub(super) fn variables<'t>(signature: &'t str, name: &str) -> Vec<&'t str> {
    let word = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$');
    let list = signature.match_indices(name).find_map(|(at, _)| {
        let rest = signature[at + name.len()..].strip_prefix('<')?;
        let whole = !signature[..at].ends_with(word);
        let open = signature.len() - rest.len() - 1;
        let close = super::chains::closing(signature.as_bytes(), open, b'<', b'>')?;
        whole.then(|| &signature[open + 1..close])
    });
    let parts = split_list(list.unwrap_or_default()).into_iter();
    parts
        .filter_map(|part| part.split_whitespace().next())
        .collect()
}

/// `Row Function(int a, Cell)` as its result and the types of its parameters.
pub(super) fn function_type(written: &str) -> Option<(&str, Vec<&str>)> {
    let written = written.trim().trim_end_matches('?');
    let bytes = written.as_bytes();
    if bytes.last() != Some(&b')') {
        return None;
    }
    let mut depth = 0_usize;
    let open = bytes.iter().enumerate().rev().find_map(|(at, &byte)| {
        match byte {
            b')' => depth += 1,
            b'(' => depth = depth.saturating_sub(1),
            _ => {}
        }
        (depth == 0).then_some(at)
    })?;
    let head = written[..open].trim_end();
    // `T Function<T>(T a)`
    let head = match head.strip_suffix('>') {
        Some(_) => head[..head.rfind("Function<")? + "Function".len()].trim_end(),
        None => head,
    };
    let result = head.strip_suffix("Function")?;
    if !result.is_empty() && !result.ends_with([' ', '?', '>', ')']) {
        return None;
    }
    let list = listed(&written[open + 1..written.len() - 1]);
    let types = list
        .into_iter()
        .filter(|parameter| !parameter.named)
        .map(|parameter| parameter.written)
        .collect();
    let result = result.trim();
    Some((if result.is_empty() { "?" } else { result }, types))
}

/// What the members of the platform of Dart give of a value, where Java and C# have none of the
/// name.
pub(super) fn member(value: &str, name: &str) -> Option<String> {
    let (head, arguments) = parts(value);
    match arguments.as_slice() {
        [key, item] if head.ends_with("Map") => match name {
            "keys" => Some(format!("Iterable<{key}>")),
            "values" => Some(format!("Iterable<{item}>")),
            "entries" => Some(format!("Iterable<MapEntry<{key},{item}>>")),
            _ => None,
        },
        [key, item] if head == "MapEntry" => match name {
            "key" => known(key),
            "value" => known(item),
            _ => None,
        },
        [one] => match name {
            "single" | "firstOrNull" | "lastOrNull" | "singleOrNull" | "firstWhere"
            | "lastWhere" | "singleWhere" | "removeAt" | "current" => known(one),
            "where" | "followedBy" | "toSet" | "skipWhile" | "getRange" => Some(value.to_owned()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a lambda that a method of the platform of Dart takes gets an element first.
pub(super) fn takes_element(name: &str) -> bool {
    matches!(
        name,
        "where"
            | "every"
            | "any"
            | "expand"
            | "firstWhere"
            | "lastWhere"
            | "singleWhere"
            | "indexWhere"
            | "lastIndexWhere"
            | "removeWhere"
            | "retainWhere"
            | "skipWhile"
            | "listen"
            | "asyncMap"
            | "asyncExpand"
            | "then"
    )
}

/// The value of a future where a member of the value is asked for: `(await load()).name`.
pub(super) fn awaited<'t>(value: &'t str, name: &str) -> &'t str {
    let (head, arguments) = parts(value);
    match arguments.as_slice() {
        [one]
            if head == AWAITED
                && !matches!(
                    name,
                    "then" | "catchError" | "whenComplete" | "timeout" | "asStream" | "ignore"
                ) =>
        {
            one
        }
        _ => value,
    }
}

/// `Future` and `FutureOr` of Dart. The `Future` of Java gives its value by `get` alone.
pub(super) const AWAITED: &str = "Awaited";

#[cfg(test)]
mod tests {
    use super::{Parameter, function_type, parameters, variables};

    #[test]
    fn type_parameters_go_without_their_bounds() {
        for (signature, name, expected) in [
            (
                "class Rows<K extends Key<K>, V> extends Base<V>",
                "Rows",
                vec!["K", "V"],
            ),
            ("V find<V>(int a)", "find", vec!["V"]),
            ("class Row extends Rows<int, Row>", "Row", vec![]),
            ("List<Row> all()", "all", vec![]),
        ] {
            assert_eq!(variables(signature, name), expected, "{signature}");
        }
    }

    #[test]
    fn parameters_are_read_with_their_types() {
        let read = |signature: &'static str| {
            let list = parameters(signature, "f").unwrap_or_default();
            list.into_iter()
                .map(
                    |Parameter {
                         written,
                         name,
                         named,
                     }| (written, name, named),
                )
                .collect::<Vec<_>>()
        };
        for (signature, expected) in [
            ("void f()", vec![]),
            (
                "Future<T> f<T>(Future<T> Function(Client) fn)",
                vec![("Future<T> Function(Client)", "fn", false)],
            ),
            (
                "f(int a, {required Row row, final Cell? c = const Cell(1), this.onTap})",
                vec![
                    ("int", "a", false),
                    ("Row", "row", true),
                    ("Cell?", "c", true),
                    ("", "onTap", true),
                ],
            ),
            (
                "f(Map<String, Row> a, [int b = 1])",
                vec![("Map<String, Row>", "a", false), ("int", "b", false)],
            ),
            (
                "f(void run(Row row))",
                vec![("void run(Row row)", "", false)],
            ),
        ] {
            assert_eq!(read(signature), expected, "{signature}");
        }
    }

    #[test]
    fn function_types_have_a_result_and_parameters() {
        for (written, expected) in [
            ("void Function(Row)", Some(("void", vec!["Row"]))),
            (
                "Future<T> Function(Row row, List<Cell> cells)?",
                Some(("Future<T>", vec!["Row", "List<Cell>"])),
            ),
            (
                "Row Function(int) Function(Cell c, {int d})",
                Some(("Row Function(int)", vec!["Cell"])),
            ),
            ("Function(Row)", Some(("?", vec!["Row"]))),
            ("T Function<T>(T a)", Some(("T", vec!["T"]))),
            ("Row", None),
            ("MyFunction(Row)", None),
            (")", None),
            ("Function<(", None),
        ] {
            assert_eq!(function_type(written), expected, "{written}");
        }
    }
}
