//! Kotlin in the values of `flow.rs`: function types and results as Kotlin writes them, what its
//! collections and scope functions give, and what they hand to a lambda.

use super::flow::known;
#[cfg(feature = "lang-kotlin")]
use super::{Binding, Confidence, DepthGuard, Ids, Imports, Index, Outcome, Receiver, Ref};
use crate::domain::type_text::{list, parts};

/// `Cat` and `Row`, `Int` of `(Row, Int) -> Cat`; the receiver of `Row.() -> Unit` is no parameter.
pub(super) fn function_type(written: &str) -> Option<(&str, Vec<&str>)> {
    let written = written.trim().trim_end_matches('?');
    let mut written = written.strip_prefix("suspend ").unwrap_or(written);
    // `((Row) -> Cat)?`
    while written.starts_with('(')
        && super::chains::closing(written.as_bytes(), 0, b'(', b')') == Some(written.len() - 1)
    {
        written = written[1..written.len() - 1].trim();
    }
    let mut depth = 0_usize;
    let bytes = written.as_bytes();
    let arrow = (0..bytes.len()).find(|&at| {
        match bytes[at] {
            b'(' | b'<' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'>' if at > 0 && bytes[at - 1] != b'-' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && bytes[at..].starts_with(b"->")
    })?;
    let before = written[..arrow].trim_end();
    let inner = before.strip_suffix(')')?;
    let mut depth = 1_usize;
    let open = inner.bytes().enumerate().rev().find_map(|(at, byte)| {
        match byte {
            b')' => depth += 1,
            b'(' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    })?;
    let parameters = list(&inner[open + 1..])
        .into_iter()
        .map(|part| match part.split_once(": ") {
            Some((name, written)) if !name.contains(['<', '(']) => written.trim(),
            _ => part.trim(),
        })
        .filter(|part| !part.is_empty())
        .collect();
    Some((written[arrow + 2..].trim(), parameters))
}

/// The declared result of `fun first(cats: List<Cat>): Cat`.
pub(super) fn result<'t>(header: &'t str, name: &str) -> Option<&'t str> {
    let open = crate::domain::places::places(header, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| header[at..].starts_with('('))?;
    let close = super::chains::closing(header.as_bytes(), open, b'(', b')')?;
    let written = header[close + 1..].trim_start().strip_prefix(':')?;
    let mut depth = 0_usize;
    let bytes = written.as_bytes();
    let end = (0..bytes.len()).find(|&at| {
        match bytes[at] {
            b'(' | b'<' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'>' if at > 0 && bytes[at - 1] != b'-' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && (matches!(bytes[at], b'=' | b'{') || written[at..].starts_with(" where "))
    });
    let written = written[..end.unwrap_or(written.len())].trim();
    (!written.is_empty()).then_some(written)
}

/// `List<T>` of `fun <T> List<T>.second(): T`.
pub(super) fn receiver<'t>(header: &'t str, name: &str) -> Option<&'t str> {
    let at = crate::domain::places::places(header, name)
        .map(|(at, _)| at)
        .find(|&at| header[..at].ends_with('.') && header[at + name.len()..].starts_with('('))?;
    let before = header[..at].trim_end_matches(['.', '?']);
    let rest = &before[before.find("fun ")? + "fun ".len()..];
    let rest = rest.trim_start();
    if rest.starts_with('<') {
        let close = super::chains::closing(rest.as_bytes(), 0, b'<', b'>')?;
        return Some(rest[close + 1..].trim());
    }
    Some(rest)
}

/// `K` and `V` of `class Rows<K : Key, out V>` and `fun <K : Key, V> find(key: K): V`.
pub(super) fn variables<'t>(header: &'t str, name: &str) -> Vec<&'t str> {
    let behind = |at: usize| header[at..].starts_with('<').then_some(at);
    let open = match header.find("fun <") {
        Some(at) => Some(at + "fun ".len()),
        None => {
            crate::domain::places::places(header, name).find_map(|(at, _)| behind(at + name.len()))
        }
    };
    let Some(open) = open else { return Vec::new() };
    let Some(close) = super::chains::closing(header.as_bytes(), open, b'<', b'>') else {
        return Vec::new();
    };
    list(&header[open + 1..close])
        .into_iter()
        .filter_map(|part| {
            part.split(':')
                .next()?
                .split_whitespace()
                .find(|word| !matches!(*word, "in" | "out" | "reified"))
        })
        .collect()
}

/// The first bound of the type parameter `variable`: `Cat` of `<T : Cat>`.
pub(super) fn bound<'t>(header: &'t str, name: &str, variable: &str) -> Option<&'t str> {
    let open = match header.find("fun <") {
        Some(at) => at + "fun ".len(),
        None => crate::domain::places::places(header, name)
            .map(|(at, _)| at + name.len())
            .find(|&at| header[at..].starts_with('<'))?,
    };
    let close = super::chains::closing(header.as_bytes(), open, b'<', b'>')?;
    // `fun <T> open(row: T) where T : Row`
    let clause = header
        .split_once(" where ")
        .map_or("", |(_, clause)| clause);
    let clause = clause.split(['=', '{']).next().unwrap_or(clause);
    list(&header[open + 1..close])
        .into_iter()
        .chain(list(clause))
        .find_map(|part| {
            let (named, bound) = part.split_once(':')?;
            (named.split_whitespace().next_back() == Some(variable)).then(|| bound.trim())
        })
}

/// `Fox` and `.dog` of `(pet as Fox).dog`.
pub(super) fn cast(path: &str) -> Option<(&str, &str)> {
    path.starts_with('(').then_some(())?;
    let close = super::chains::closing(path.as_bytes(), 0, b'(', b')')?;
    let inner = &path[1..close];
    let (_, written) = inner
        .split_once(" as? ")
        .or_else(|| inner.split_once(" as "))?;
    let rest = path[close + 1..].trim_start_matches(['?', '!']);
    (!rest.contains(['(', '[', '{'])).then_some((written, rest))
}

/// `cats.filter().first()` of `cats.filter { it.old }.first()`.
pub(super) fn without_lambdas(path: &str) -> Option<String> {
    let mut plain = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        let before = rest[..open].trim_end();
        plain.push_str(before);
        if !before.ends_with(')') {
            plain.push_str("()");
        }
        let close = super::chains::closing(rest.as_bytes(), open, b'{', b'}')?;
        rest = &rest[close + 1..];
    }
    plain.push_str(rest);
    Some(plain)
}

/// The list that a function of the library makes of its arguments: `List` of `listOf`.
pub(super) fn made_list(name: &str) -> Option<&'static str> {
    Some(match name {
        "listOf" | "mutableListOf" | "arrayListOf" | "listOfNotNull" => "List",
        "setOf" | "mutableSetOf" | "hashSetOf" => "Set",
        "arrayOf" => "Array",
        "sequenceOf" => "Sequence",
        "flowOf" => "Flow",
        "mutableStateOf" => "State",
        "Pair" => "Pair",
        "MutableStateFlow" => "StateFlow",
        _ => return None,
    })
}

/// Whether a function of the library gives what its lambda gives, in some form.
pub(super) fn follows_lambda(name: &str) -> bool {
    matches!(
        name,
        "map"
            | "mapNotNull"
            | "mapIndexed"
            | "mapIndexedNotNull"
            | "flatMap"
            | "let"
            | "run"
            | "with"
            | "use"
            | "associateBy"
            | "associateWith"
            | "groupBy"
            | "firstNotNullOf"
            | "firstNotNullOfOrNull"
            | "runCatching"
            | "withContext"
            | "coroutineScope"
            | "async"
            | "buildList"
            | "runBlocking"
            | "getOrPut"
            | "getOrElse"
            | "lazy"
            | "remember"
            | "generateSequence"
    )
}

/// What a member or function of the library gives on a value, `given` being the value of its
/// lambda.
pub(super) fn member(value: &str, name: &str, given: Option<&str>) -> Option<String> {
    let given = given.and_then(known);
    // Functions that every value has.
    match name {
        "also" | "apply" | "takeIf" | "takeUnless" | "onEach" | "onEachIndexed" => {
            return known(value);
        }
        "let" | "run" | "use" => return given,
        _ => {}
    }
    let (head, arguments) = parts(value);
    if let [key, item] = arguments.as_slice()
        && head.ends_with("Map")
    {
        return match name {
            "getValue" | "getOrPut" | "getOrDefault" | "getOrElse" | "get" | "remove" => {
                known(item)
            }
            "values" => Some(format!("List<{item}>")),
            "keys" => Some(format!("Set<{key}>")),
            "entries" => Some(format!("Set<Entry<{key},{item}>>")),
            "toList" => Some(format!("List<({key},{item})>")),
            "filter" | "filterKeys" | "filterValues" | "filterNot" | "toMap" | "toMutableMap"
            | "toSortedMap" | "plus" | "minus" => known(value),
            "mapValues" => Some(format!("Map<{key},{}>", given?)),
            "mapKeys" => Some(format!("Map<{},{item}>", given?)),
            "map" | "mapNotNull" => Some(format!("List<{}>", given?)),
            _ => None,
        };
    }
    if let ("Pair" | "Triple", [_, _, ..]) = (head, arguments.as_slice()) {
        return match name {
            "first" => known(arguments[0]),
            "second" => known(arguments[1]),
            "third" => arguments.get(2).and_then(|third| known(third)),
            "copy" => known(value),
            _ => None,
        };
    }
    if let ("Entry", [key, item]) = (head, arguments.as_slice()) {
        return match name {
            "key" | "component1" => known(key),
            "value" | "component2" => known(item),
            _ => None,
        };
    }
    let one = match value.strip_suffix("[]") {
        Some(one) => one,
        None => match arguments.as_slice() {
            [one] if holds(head) => one,
            [one] if matches!(head, "Lazy" | "StateFlow" | "MutableStateFlow" | "State") => {
                return (name == "value").then(|| known(one)).flatten();
            }
            [one] if matches!(head, "Result" | "Deferred") => {
                return matches!(name, "getOrThrow" | "getOrNull" | "getOrElse" | "await")
                    .then(|| known(one))
                    .flatten();
            }
            _ => return None,
        },
    };
    let element = |list: &str| {
        let (head, arguments) = parts(list);
        match arguments.as_slice() {
            [one] if holds(head) => known(one),
            _ => list.strip_suffix("[]").and_then(known),
        }
    };
    match name {
        "first" | "last" | "firstOrNull" | "lastOrNull" | "single" | "singleOrNull" | "random"
        | "randomOrNull" | "find" | "findLast" | "elementAt" | "elementAtOrNull" | "getOrNull"
        | "getOrElse" | "get" | "maxBy" | "minBy" | "maxByOrNull" | "minByOrNull" | "max"
        | "min" | "maxOrNull" | "minOrNull" | "maxWith" | "minWith" | "maxWithOrNull"
        | "minWithOrNull" | "removeFirst" | "removeLast" | "removeFirstOrNull"
        | "removeLastOrNull" | "removeAt" | "reduce" | "reduceOrNull" | "next" | "component1"
        | "component2" | "component3" | "component4" | "component5" => known(one),
        "map" | "mapNotNull" | "mapIndexed" | "mapIndexedNotNull" => {
            Some(format!("List<{}>", given?))
        }
        "flatMap" => Some(format!("List<{}>", element(&given?)?)),
        "firstNotNullOf" | "firstNotNullOfOrNull" => given,
        "associateBy" => Some(format!("Map<{},{one}>", given.as_deref().unwrap_or("?"))),
        "associateWith" => Some(format!("Map<{one},{}>", given?)),
        "groupBy" => Some(format!(
            "Map<{},List<{one}>>",
            given.as_deref().unwrap_or("?")
        )),
        "partition" => Some(format!("Pair<List<{one}>,List<{one}>>")),
        "chunked" | "windowed" => Some(format!("List<List<{one}>>")),
        "zip" | "zipWithNext" => None,
        "flatten" => Some(format!("List<{}>", element(one)?)),
        "withIndex" => Some(format!("List<(Int,{one})>")),
        "indices" | "size" | "count" | "isEmpty" | "joinToString" => None,
        "toSet" | "toMutableSet" | "toHashSet" | "union" | "intersect" | "subtract" => {
            Some(format!("Set<{one}>"))
        }
        "iterator" | "listIterator" => Some(format!("Iterator<{one}>")),
        "toTypedArray" => Some(format!("Array<{one}>")),
        "asSequence" => Some(format!("Sequence<{one}>")),
        "filter" | "filterNot" | "filterNotNull" | "filterIndexed" | "sorted" | "sortedBy"
        | "sortedByDescending" | "sortedWith" | "sortedDescending" | "reversed" | "asReversed"
        | "distinct" | "distinctBy" | "take" | "takeLast" | "takeWhile" | "takeLastWhile"
        | "drop" | "dropLast" | "dropWhile" | "dropLastWhile" | "plus" | "minus" | "toList"
        | "toMutableList" | "shuffled" | "slice" | "subList" | "orEmpty" | "ifEmpty"
        | "asIterable" | "asFlow" | "toCollection" | "constrainOnce" | "flowOn" => {
            Some(format!("List<{one}>"))
        }
        _ => None,
    }
}

/// The parameter `place` of the lambda that a function of the library takes on a value.
pub(super) fn lambda(value: &str, name: &str, place: usize) -> Option<String> {
    if matches!(name, "let" | "also" | "takeIf" | "takeUnless" | "use") {
        return (place == 0).then(|| known(value)).flatten();
    }
    let (head, arguments) = parts(value);
    if let [key, item] = arguments.as_slice()
        && head.ends_with("Map")
    {
        return match name {
            "filterKeys" => (place == 0).then(|| known(key)).flatten(),
            "filterValues" => (place == 0).then(|| known(item)).flatten(),
            "getOrPut" | "getOrElse" => None,
            _ => (place == 0).then(|| format!("Entry<{key},{item}>")),
        };
    }
    let one = match value.strip_suffix("[]") {
        Some(one) => one,
        None => match arguments.as_slice() {
            [one] if holds(head) || matches!(head, "StateFlow" | "MutableStateFlow") => one,
            _ => return None,
        },
    };
    match name {
        "forEachIndexed" | "mapIndexed" | "filterIndexed" | "onEachIndexed"
        | "mapIndexedNotNull" => (place == 1).then(|| known(one)).flatten(),
        "fold" => (place == 1).then(|| known(one)).flatten(),
        "reduce" | "reduceOrNull" | "sortedWith" | "zipWithNext" => {
            (place < 2).then(|| known(one)).flatten()
        }
        "getOrElse" | "ifEmpty" | "getOrNull" => None,
        _ => (place == 0).then(|| known(one)).flatten(),
    }
}

/// Whether a type of the library with one argument holds values of it.
fn holds(head: &str) -> bool {
    [
        "List",
        "Set",
        "Collection",
        "Iterable",
        "Iterator",
        "Array",
        "Sequence",
        "Deque",
        "Flow",
        "Queue",
    ]
    .iter()
    .any(|kind| head.ends_with(kind))
        && !head.ends_with("StateFlow")
}

#[cfg(feature = "lang-kotlin")]
impl Index<'_> {
    /// `Fox` in the lambda of `build { go() }` under `fun build(run: Fox.() -> Unit)`; a function
    /// whose lambda has no receiver leaves the class around it.
    pub(super) fn kotlin_lambda_receiver(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        binding: &Binding,
        callee: &str,
    ) -> Receiver {
        let Some(_guard) = DepthGuard::enter() else {
            return Receiver::Unknown;
        };
        // A lambda without a receiver leaves the one around it.
        let around = || {
            let (line, byte) = (binding.line, binding.value_byte);
            match self.kotlin_receiver_binding(file, reference.scope, line, byte) {
                Some(outer) => self.kotlin_receiver_type(file, imports, reference, outer),
                None => Receiver::Known(Ids::new(), Confidence::Exact),
            }
        };
        // The call stands in front of its lambda, where another receiver is meant.
        let call = super::receiver_call(callee, reference.scope, binding.line, binding.value_byte);
        let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
            return around();
        };
        let &[(target, _)] = targets.as_slice() else {
            return around();
        };
        let declared = &self.symbols[target as usize];
        let types = super::overloads::parameter_list(self.header(target), &declared.name, true)
            .and_then(|list| {
                list.last()
                    .map(|last| super::overloads::written_type(last, true))
            })
            .and_then(|written| written.split_once(".("))
            .filter(|(receiver, _)| !receiver.contains(['(', ' ']))
            .and_then(|(receiver, _)| {
                let scope = target - self.base[declared.file as usize];
                let name = receiver.split('<').next()?;
                self.resolve_type(declared.file, None, Some(scope), name)
            });
        match types {
            Some((types, _)) => Receiver::Known(types, Confidence::Inferred),
            None => around(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_state_results_and_parameters() {
        assert_eq!(
            result(
                "fun <T : Cat> first(cats: List<T>, or: () -> T): T?",
                "first"
            ),
            Some("T?")
        );
        assert_eq!(result("fun go() = 1", "go"), None);
        assert_eq!(
            result("fun load(): (Cat) -> Dog = { it.dog }", "load"),
            Some("(Cat) -> Dog")
        );
        assert_eq!(
            variables("fun <reified K : Key, V> find(key: K): V", "find"),
            ["K", "V"]
        );
        assert_eq!(
            variables("class Box<out T : Cat>(val held: T)", "Box"),
            ["T"]
        );
        assert_eq!(
            bound("class Box<out T : Cat>(val held: T)", "Box", "T"),
            Some("Cat")
        );
        for (written, expected) in [
            ("(Row, Int) -> Cat", Some(("Cat", vec!["Row", "Int"]))),
            ("((row: Row) -> Cat)?", Some(("Cat", vec!["Row"]))),
            ("Row.(Int) -> Unit", Some(("Unit", vec!["Int"]))),
            ("suspend () -> (Cat) -> Dog", Some(("(Cat) -> Dog", vec![]))),
            ("Map<String, (Int) -> Row>", None),
            ("Row", None),
        ] {
            assert_eq!(function_type(written), expected, "{written}");
        }
    }

    #[test]
    fn collections_give_what_they_hold() {
        for (value, name, given, expected) in [
            ("List<#1>", "first", None, Some("#1")),
            ("MutableList<#1>", "filter", None, Some("List<#1>")),
            ("List<#1>", "map", Some("#2"), Some("List<#2>")),
            ("List<#1>", "map", None, None),
            ("List<#1>", "flatMap", Some("List<#2>"), Some("List<#2>")),
            (
                "List<#1>",
                "groupBy",
                Some("String"),
                Some("Map<String,List<#1>>"),
            ),
            ("Map<String,#1>", "values", None, Some("List<#1>")),
            ("Entry<String,#1>", "value", None, Some("#1")),
            ("#1", "let", Some("#2"), Some("#2")),
            ("#1", "also", None, Some("#1")),
            ("#1", "first", None, None),
        ] {
            assert_eq!(
                member(value, name, given).as_deref(),
                expected,
                "{value}.{name}"
            );
        }
        assert_eq!(
            lambda("Map<String,#1>", "forEach", 0).as_deref(),
            Some("Entry<String,#1>")
        );
        assert_eq!(lambda("List<#1>", "forEachIndexed", 0), None);
        assert_eq!(
            lambda("List<#1>", "forEachIndexed", 1).as_deref(),
            Some("#1")
        );
    }
}
