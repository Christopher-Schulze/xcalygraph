//! Swift in the values of `flow.rs`: its types in the words that all languages share there
//! (`Array<Cat>` for `[Cat]`, `Func<Cat,Dog>` for `(Cat) -> Dog`), what its collections give and
//! what they hand to a closure. An optional is what it holds.

use super::flow::known;
use crate::domain::type_text::{list, parts};

/// Where the arrow of a function type stands outside of every bracket.
fn arrow(written: &str) -> Option<usize> {
    let bytes = written.as_bytes();
    let mut depth = 0_usize;
    (0..bytes.len()).find(|&at| {
        match bytes[at] {
            b'(' | b'<' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b'>' if at > 0 && bytes[at - 1] != b'-' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && bytes[at..].starts_with(b"->")
    })
}

/// The bracket that closes the one at the start.
fn whole(written: &str, open: u8, close: u8) -> Option<&str> {
    let end = super::chains::closing(written.as_bytes(), 0, open, close)?;
    (end + 1 == written.len()).then(|| written[1..end].trim())
}

/// A type of Swift in the words of the value flow; nothing for one that is not read.
pub(super) fn plain(written: &str) -> Option<String> {
    plain_at(written, 0)
}

fn plain_at(written: &str, depth: usize) -> Option<String> {
    if depth > 6 {
        return None;
    }
    let mut written = written.trim();
    loop {
        let before = written.len();
        for word in [
            "inout ",
            "any ",
            "some ",
            "borrowing ",
            "consuming ",
            "isolated ",
            "sending ",
            "@escaping ",
            "@autoclosure ",
            "@Sendable ",
            "@MainActor ",
            "@ViewBuilder ",
        ] {
            written = written.strip_prefix(word).unwrap_or(written).trim_start();
        }
        if written.len() == before {
            break;
        }
    }
    if let Some(at) = arrow(written) {
        let before = written[..at].trim_end();
        let before = ["rethrows", "throws", "async"]
            .iter()
            .fold(before, |before, word| {
                before.strip_suffix(word).unwrap_or(before).trim_end()
            });
        let taken = whole(before, b'(', b')')?;
        let mut types = Vec::new();
        for part in list(taken).into_iter().filter(|part| !part.is_empty()) {
            let part = part.split_once(": ").map_or(part, |(_, written)| written);
            types.push(plain_at(part, depth + 1).unwrap_or_else(|| "?".to_owned()));
        }
        types.push(plain_at(&written[at + 2..], depth + 1).unwrap_or_else(|| "?".to_owned()));
        return Some(format!("Func<{}>", types.join(",")));
    }
    let written = written.trim_end_matches(['?', '!']).trim_end();
    if let Some(inner) = whole(written, b'[', b']') {
        let mut depth_of = 0_usize;
        let colon = inner.bytes().position(|byte| {
            match byte {
                b'(' | b'<' | b'[' => depth_of += 1,
                b')' | b'>' | b']' => depth_of = depth_of.saturating_sub(1),
                _ => {}
            }
            depth_of == 0 && byte == b':'
        });
        let one = |written: &str| plain_at(written, depth + 1).unwrap_or_else(|| "?".to_owned());
        return Some(match colon {
            Some(at) => format!(
                "Dictionary<{},{}>",
                one(&inner[..at]),
                one(&inner[at + 1..])
            ),
            None => format!("Array<{}>", one(inner)),
        });
    }
    if let Some(inner) = whole(written, b'(', b')') {
        let items = list(inner);
        if let [only] = items.as_slice() {
            return plain_at(only, depth + 1);
        }
        let mut found = Vec::new();
        for item in items {
            // `(cat: Cat, dog: Dog)` keeps the names of its parts.
            let (name, written) = match item.split_once(':') {
                Some((name, written))
                    if name.chars().all(|ch| ch.is_alphanumeric() || ch == '_') =>
                {
                    (Some(name), written)
                }
                _ => (None, item),
            };
            let one = plain_at(written, depth + 1).unwrap_or_else(|| "?".to_owned());
            found.push(name.map_or_else(|| one.clone(), |name| format!("{name}={one}")));
        }
        return (!found.is_empty()).then(|| format!("({})", found.join(",")));
    }
    let (head, arguments) = parts(written);
    if head == "Optional"
        && let [one] = arguments.as_slice()
    {
        return plain_at(one, depth + 1);
    }
    let head = head.strip_prefix("Swift.").unwrap_or(head);
    if head.is_empty() || head == "Void" || head.contains(['(', '[', ' ', '&']) {
        return None;
    }
    if arguments.is_empty() {
        return Some(head.to_owned());
    }
    let arguments: Vec<String> = arguments
        .into_iter()
        .map(|one| plain_at(one, depth + 1).unwrap_or_else(|| "?".to_owned()))
        .collect();
    Some(format!("{head}<{}>", arguments.join(",")))
}

/// The part of a tuple by its number or name: `1` and `dog` of `(cat=#1,dog=#2)`.
pub(super) fn tuple_part(value: &str, name: &str) -> Option<String> {
    let items = list(value.strip_prefix('(')?.strip_suffix(')')?);
    let item = match name.parse::<usize>() {
        Ok(number) => *items.get(number)?,
        Err(_) => items
            .iter()
            .find(|item| item.split_once('=').is_some_and(|(own, _)| own == name))?,
    };
    known(item.split_once('=').map_or(item, |(_, value)| value))
}

/// A path as `chains::indexed_steps` reads it: without `try`, `?`, `!` and the bodies of closures;
/// the first type with `as`, the first value with `??`.
pub(super) enum Path {
    Steps(String),
    /// `(pet as? Fox)` with the steps behind it.
    Cast(String, String),
}

pub(super) fn path(path: &str) -> Option<Path> {
    let mut text = path.trim();
    // Both sides of `old ? first : last` have one type.
    let choice = |text: &str| -> Option<String> {
        let (condition, rest) = text.split_once(" ? ")?;
        let (first, _) = rest.split_once(" : ")?;
        (!condition.contains(['{', '"'])).then(|| first.trim().to_owned())
    };
    let chosen;
    if let Some(first) = choice(text).filter(|_| !text.starts_with('(')) {
        chosen = first;
        text = &chosen;
    }
    if let Some(inner) = text.strip_prefix('(') {
        let close = super::chains::closing(text.as_bytes(), 0, b'(', b')')?;
        let rest = text[close + 1..].trim_start_matches(['?', '!']);
        let inner = inner[..close - 1].trim();
        for sign in [" as? ", " as! ", " as "] {
            if let Some((_, written)) = inner.split_once(sign) {
                return Some(Path::Cast(written.trim().to_owned(), steps(rest)?));
            }
        }
        let first = choice(inner);
        let inner = first.as_deref().unwrap_or(inner);
        let kept = inner.split(" ?? ").next().unwrap_or(inner);
        let plain = kept.trim_start_matches('(');
        if plain.contains(" ") && !plain.starts_with("try") && !plain.starts_with("await") {
            return None;
        }
        return Some(Path::Steps(format!("{}{}", steps(plain)?, steps(rest)?)));
    }
    for word in ["try? ", "try! ", "try ", "await "] {
        text = text.strip_prefix(word).unwrap_or(text).trim_start();
    }
    Some(Path::Steps(steps(text)?))
}

fn steps(text: &str) -> Option<String> {
    let mut text = text;
    for word in ["try? ", "try! ", "try ", "await "] {
        text = text.strip_prefix(word).unwrap_or(text).trim_start();
    }
    let plain = if text.contains('{') {
        super::kotlin_flow::without_lambdas(text)?
    } else {
        text.to_owned()
    };
    // Only behind a value: `rows[a ? 1 : 2]` keeps its brackets.
    let mut kept = String::with_capacity(plain.len());
    let mut depth = 0_usize;
    for ch in plain.chars() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '?' | '!' if depth == 0 => continue,
            _ => {}
        }
        kept.push(ch);
    }
    Some(kept)
}

/// Whether a type of the library with one argument holds values of it in a row.
fn holds(head: &str) -> bool {
    [
        "Array",
        "ArraySlice",
        "AsyncStream",
        "AsyncThrowingStream",
        "Collection",
        "ContiguousArray",
        "LazySequence",
        "OrderedSet",
        "Publisher",
        "Sequence",
        "Set",
        "TaskGroup",
        "ThrowingTaskGroup",
    ]
    .contains(&head)
}

/// What a `for` and an index give: a pair of a dictionary has the names `key` and `value`.
pub(super) fn element(value: &str) -> Option<String> {
    let (head, arguments) = parts(value);
    match arguments.as_slice() {
        [one, ..] if holds(head) => known(one),
        [key, item] if head == "Dictionary" => Some(format!("(key={key},value={item})")),
        _ => None,
    }
}

/// Whether a method of the library gives what its closure gives, in some form.
pub(super) fn follows_closure(name: &str) -> bool {
    matches!(
        name,
        "map"
            | "compactMap"
            | "flatMap"
            | "mapValues"
            | "compactMapValues"
            | "Task"
            | "run"
            | "withLock"
            | "sync"
    )
}

/// What a member or method of the library gives, `given` being the value of its closure.
pub(super) fn member(value: &str, name: &str, given: Option<&str>) -> Option<String> {
    let given = given.and_then(known);
    let (head, arguments) = parts(value);
    match (head, arguments.as_slice(), name) {
        ("Dictionary", [_, item], "removeValue" | "updateValue") => return known(item),
        ("Dictionary", [_, item], "values") => return Some(format!("Array<{item}>")),
        ("Dictionary", [key, _], "keys") => return Some(format!("Array<{key}>")),
        ("Dictionary", [..], "filter" | "merging") => return known(value),
        ("Dictionary", [key, _], "mapValues" | "compactMapValues") => {
            return Some(format!("Dictionary<{key},{}>", given?));
        }
        ("Result", [one, ..], "get") | ("Task", [one, ..], "value") => return known(one),
        ("Result", [_, rest @ ..], "map") => {
            return Some(format!("Result<{},{}>", given?, rest.join(",")));
        }
        _ => {}
    }
    let Some(one) = element(value) else {
        // `cat.map { $0.dog }` of an optional cat.
        return match name {
            "map" | "flatMap" => given,
            "unsafelyUnwrapped" => known(value),
            _ => None,
        };
    };
    match name {
        "first" | "last" | "randomElement" | "popLast" | "popFirst" | "removeFirst"
        | "removeLast" | "remove" | "min" | "max" | "next" => Some(one),
        "map" | "compactMap" => Some(format!("Array<{}>", given?)),
        "flatMap" => {
            let given = given?;
            Some(format!("Array<{}>", element(&given).unwrap_or(given)))
        }
        "filter" | "sorted" | "reversed" | "shuffled" | "dropFirst" | "dropLast" | "prefix"
        | "suffix" | "drop" | "lazy" | "union" | "intersection" | "subtracting" | "values"
        | "makeAsyncIterator" | "makeIterator" => Some(format!("Array<{one}>")),
        "enumerated" => Some(format!("Array<(offset=Int,element={one})>")),
        "joined" => Some(format!("Array<{}>", element(&one)?)),
        "split" | "chunked" => Some(format!("Array<Array<{one}>>")),
        "indices" => Some("Array<Int>".to_owned()),
        "count" | "startIndex" | "endIndex" | "firstIndex" | "lastIndex" => Some("Int".to_owned()),
        _ => None,
    }
}

/// The parameter `place` of the closure that a method of the library takes on a value.
pub(super) fn closure(value: &str, name: &str, place: usize) -> Option<String> {
    let first = |value: Option<String>| (place == 0).then_some(value).flatten();
    let (head, arguments) = parts(value);
    if let ("Dictionary", [_, item], "mapValues" | "compactMapValues") =
        (head, arguments.as_slice(), name)
    {
        return first(known(item));
    }
    if let ("Result", [one, ..], "map" | "flatMap") = (head, arguments.as_slice(), name) {
        return first(known(one));
    }
    let Some(one) = element(value) else {
        return first(
            matches!(name, "map" | "flatMap")
                .then(|| known(value))
                .flatten(),
        );
    };
    let parted = |one: &str| {
        // `pairs.map { key, value in }` takes a pair apart.
        tuple_part(one, &place.to_string()).filter(|_| one.starts_with('('))
    };
    match name {
        "reduce" => (place == 1).then_some(one),
        "sorted" | "sort" | "min" | "max" | "elementsEqual" => (place < 2).then_some(one),
        "map" | "compactMap" | "flatMap" | "filter" | "forEach" | "contains" | "first" | "last"
        | "firstIndex" | "lastIndex" | "allSatisfy" | "removeAll" | "prefix" | "drop"
        | "partition" | "split" | "count" | "sink" => {
            if place == 0 {
                Some(one)
            } else {
                parted(&one)
            }
        }
        _ => None,
    }
}

/// The types that the case `name` of an enum holds: `Dog` and `String` of `dog(Dog, name: String)`.
pub(super) fn payload(signature: &str, name: &str, part: usize) -> Option<String> {
    let open = crate::domain::places::places(signature, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with('('))?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    let items = list(&signature[open + 1..close]);
    let item = items.get(part)?;
    let written = item.split_once(": ").map_or(*item, |(_, written)| written);
    Some(
        written
            .split(" = ")
            .next()
            .unwrap_or(written)
            .trim()
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_get_the_shared_words() {
        for (written, expected) in [
            ("[Cat]", Some("Array<Cat>")),
            ("[String: [Cat]]?", Some("Dictionary<String,Array<Cat>>")),
            ("(Cat) -> Dog", Some("Func<Cat,Dog>")),
            (
                "((Cat, Int) throws -> [Dog]?)?",
                Some("Func<Cat,Int,Array<Dog>>"),
            ),
            (
                "@escaping (Result<Cat, Error>) -> Void",
                Some("Func<Result<Cat,Error>,?>"),
            ),
            ("(cat: Cat, dog: Dog)", Some("(cat=Cat,dog=Dog)")),
            ("(Cat)", Some("Cat")),
            ("any Animal", Some("Animal")),
            ("inout Row.Cell", Some("Row.Cell")),
            ("Optional<Cat>", Some("Cat")),
            ("Array<Cat>", Some("Array<Cat>")),
            ("Void", None),
            ("A & B", None),
        ] {
            assert_eq!(plain(written).as_deref(), expected, "{written}");
        }
    }

    #[test]
    fn collections_give_what_they_hold() {
        for (value, name, given, expected) in [
            ("Array<#1>", "first", None, Some("#1")),
            ("Array<#1>", "map", Some("#2"), Some("Array<#2>")),
            ("Array<#1>", "map", None, None),
            ("Array<#1>", "flatMap", Some("Array<#2>"), Some("Array<#2>")),
            ("Dictionary<String,#1>", "values", None, Some("Array<#1>")),
            ("Result<#1,Error>", "get", None, Some("#1")),
            ("#1", "map", Some("#2"), Some("#2")),
            ("#1", "first", None, None),
        ] {
            assert_eq!(
                member(value, name, given).as_deref(),
                expected,
                "{value}.{name}"
            );
        }
        for (value, name, place, expected) in [
            ("Array<#1>", "map", 0, Some("#1")),
            ("Array<#1>", "map", 1, None),
            ("Array<#1>", "reduce", 0, None),
            ("Array<#1>", "reduce", 1, Some("#1")),
            ("Array<(offset=Int,element=#1)>", "map", 1, Some("#1")),
            (
                "Dictionary<String,#1>",
                "map",
                0,
                Some("(key=String,value=#1)"),
            ),
            ("#1", "map", 0, Some("#1")),
            ("#1", "filter", 0, None),
        ] {
            assert_eq!(
                closure(value, name, place).as_deref(),
                expected,
                "{value}.{name} {place}"
            );
        }
        assert_eq!(tuple_part("(cat=#1,dog=#2)", "dog").as_deref(), Some("#2"));
        assert_eq!(tuple_part("(#1,#2)", "1").as_deref(), Some("#2"));
        assert_eq!(
            payload("case dog(Dog, name: String)", "dog", 1).as_deref(),
            Some("String")
        );
    }
}
