//! Dart in the values of `flow.rs`: function types and parameter lists as Dart writes them, and
//! what its collections and futures give.

use super::flow::known;
use super::{Imports, Index, NONE, Outcome};
use crate::domain::facts::Ref;
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;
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

/// Whether a signature declares a constructor of a class: `factory Row.first(int a)`,
/// `const Row.named(this.a)`.
pub(super) fn constructs(signature: &str, class: &str) -> bool {
    let mut rest = signature.trim_start();
    let mut made = false;
    while let Some((word, behind)) = rest.split_once(' ')
        && matches!(word, "factory" | "const" | "external" | "new")
    {
        made |= word == "factory";
        rest = behind.trim_start();
    }
    made || rest
        .strip_prefix(class)
        .is_some_and(|behind| behind.starts_with(['.', '(']))
}

/// `Bloc<S>` for `B` of `void test<B extends Bloc<S>, S>(..)`.
pub(super) fn bound<'t>(signature: &'t str, name: &str, variable: &str) -> Option<&'t str> {
    let open = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with('<'))?;
    let close = super::chains::closing(signature.as_bytes(), open, b'<', b'>')?;
    split_list(&signature[open + 1..close])
        .into_iter()
        .find_map(|part| {
            part.trim()
                .strip_prefix(variable)?
                .strip_prefix(" extends ")
        })
}

/// The types above one of the platform for which a project writes extensions.
fn above(name: &str) -> &'static [&'static str] {
    match name {
        "List" | "Set" | "Queue" | "LinkedHashSet" | "HashSet" | "ListQueue" => &["Iterable"],
        "Uint8List"
        | "Int32List"
        | "Uint16List"
        | "Uint32List"
        | "Float32List"
        | "Float64List"
        | "UnmodifiableListView" => &["List", "Iterable"],
        "LinkedHashMap" | "HashMap" | "SplayTreeMap" => &["Map"],
        "String" => &["Pattern", "Comparable"],
        "int" | "double" => &["num", "Comparable"],
        "num" | "DateTime" | "Duration" | "BigInt" => &["Comparable"],
        _ => &[],
    }
}

impl Index<'_> {
    /// The method of an extension on a type that the project does not declare: of the type that a
    /// receiver has (`subscriptions.pauseAll()` with `extension on Iterable<StreamSubscription>`),
    /// or the only one the file sees where a function of another package gives the receiver
    /// (`check(row).isRow()` with `extension on Subject<Row>`).
    pub(super) fn dart_extension(
        &self,
        (file, imports): (u32, &Imports),
        reference: &Ref,
        receiver: Option<&str>,
        outcome: &Outcome,
    ) -> Option<Outcome> {
        if self.file_type(file) != Some(FileType::Dart) {
            return None;
        }
        let own = self.module_of(file);
        let methods = self.by_name.get(reference.name.as_str())?;
        let added = methods.iter().copied().filter_map(|method| {
            let record = &self.symbols[method as usize];
            if record.parent == NONE || !record.kind.is_callable() {
                return None;
            }
            let extension = &self.symbols[record.parent as usize];
            let written = super::imports::extended_type(&extension.signature)?;
            let module = self.module_of(record.file);
            let seen = module == own || imports.modules.contains(&module);
            seen.then_some((method, written))
        });
        let added: Vec<(u32, &str)> = added.collect();
        // `(first, second).join()` with `extension on (Row, Row)`
        let record = |text: &str| {
            let inner = text.trim().strip_prefix('(')?.strip_suffix(')')?;
            let parts = split_list(inner).into_iter();
            // `(first, second,)`
            let count = parts.filter(|part| !part.trim().is_empty()).count();
            (count > 1).then_some(count)
        };
        let places = receiver.and_then(record).or_else(|| {
            let written = reference.qualifier.as_deref()?;
            receiver.is_none().then(|| record(written))?
        });
        let mut fitting: Vec<u32> = match receiver {
            _ if places.is_some() => {
                let own = added
                    .iter()
                    .filter(|(_, written)| record(written) == places);
                own.map(|&(method, _)| method).collect()
            }
            Some(value) => {
                let (head, arguments) = parts(value);
                if head.starts_with('#') || !head.starts_with(char::is_alphabetic) {
                    return None;
                }
                let names = std::iter::once(&head).chain(above(head));
                names
                    .chain(&["Object"])
                    .map(|name| {
                        let own = added.iter().filter(|(_, written)| {
                            let (extended, wanted) = parts(written);
                            extended == *name && self.dart_takes(&wanted, &arguments)
                        });
                        own.map(|&(method, _)| method).collect::<Vec<u32>>()
                    })
                    .find(|own| !own.is_empty())?
            }
            None => {
                let steps = super::chains::indexed_steps(reference.qualifier.as_deref()?);
                let first = steps.as_ref().and_then(|steps| steps.first());
                let outside = first
                    .is_some_and(|first| first.call && !self.dart_function(first.name))
                    && !imports.externals.is_empty()
                    && !matches!(outcome, Outcome::Targets(..));
                // Nothing else of the project has the name.
                let only = || {
                    let named = methods.iter().filter(|&&method| {
                        let record = &self.symbols[method as usize];
                        self.file_type(record.file) == Some(FileType::Dart)
                            && record.kind.is_callable()
                    });
                    named.count() == 1 && !matches!(outcome, Outcome::Targets(..))
                };
                if !outside && !only() {
                    return None;
                }
                added.iter().map(|&(method, _)| method).collect()
            }
        };
        fitting.dedup();
        // A type of the project has its members already.
        let mut outer = fitting.into_iter().filter(|&method| {
            let extension = self.symbols[method as usize].parent;
            self.dart_extends(extension).is_empty()
        });
        let method = outer.next().filter(|_| outer.next().is_none())?;
        let targets = smallvec::smallvec![(method, Confidence::Inferred)];
        Some(Outcome::Targets(targets, Confidence::Inferred))
    }

    /// Whether the project has a function or type of a name, which can give a value of its own.
    fn dart_function(&self, name: &str) -> bool {
        let named = self.by_name.get(name).into_iter().flatten();
        named.into_iter().any(|&symbol| {
            let record = &self.symbols[symbol as usize];
            self.file_type(record.file) == Some(FileType::Dart)
                && (record.kind.is_callable() || record.kind.is_type())
        })
    }

    /// Whether the arguments of a type can be those that an extension asks for: `Row` is no
    /// `String`, a type parameter takes any.
    fn dart_takes(&self, wanted: &[&str], given: &[&str]) -> bool {
        wanted.len() != given.len()
            || wanted.iter().zip(given).all(|(wanted, given)| {
                let (wanted, _) = parts(wanted.trim());
                let (given, _) = parts(given.trim());
                let wanted = wanted.trim_end_matches('?');
                let variable = wanted.len() <= 2;
                let known = !matches!(given, "?" | "" | "dynamic" | "Object");
                let named = |given: &str| match super::flow::class_of(given) {
                    Some(class) => self.symbols[class as usize].name.as_str() == wanted,
                    None => given == wanted || above(given).contains(&wanted),
                };
                let general = matches!(wanted, "Object" | "dynamic");
                // A class can stand below the one that is asked for.
                variable || general || !known || given.starts_with('#') || named(given)
            })
    }
}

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
