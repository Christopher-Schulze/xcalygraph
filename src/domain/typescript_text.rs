//! Readings of stored TypeScript declaration text.

/// Utility types whose members are those of their first argument.
const TRANSPARENT: [&str; 6] = [
    "Readonly",
    "Partial",
    "Required",
    "NonNullable",
    "Omit",
    "Pick",
];

/// Names of the types an alias declaration stands for: `type A = B`, `B<T>`, `ns.B`,
/// `Omit<B, "x">` and every named part of `B & C`. Unions and computed types name none.
pub fn alias_targets(signature: &str) -> Vec<&str> {
    let Some(equals) = top_level(signature, b'=').next() else {
        return Vec::new();
    };
    let text = signature[equals + 1..].trim().trim_end_matches(';');
    if top_level(text, b'|').next().is_some() || top_level(text, b'?').next().is_some() {
        return Vec::new();
    }
    let mut start = 0;
    let mut targets = Vec::new();
    for end in top_level(text, b'&').chain(std::iter::once(text.len())) {
        targets.extend(named(text[start..end].trim()));
        start = (end + 1).min(text.len());
    }
    targets
}

/// `Store` of `Readonly<Store>` and the other utility types that keep members.
#[cfg(feature = "lang-typescript")]
pub fn unwrapped_utility(text: &str) -> Option<&str> {
    let (name, rest) = text.split_once('<')?;
    TRANSPARENT.contains(&name).then_some(())?;
    split(rest.strip_suffix('>')?, b',').first().copied()
}

fn named(text: &str) -> Option<&str> {
    let (name, arguments) = match text.split_once('<') {
        Some((name, rest)) => (name.trim_end(), Some(rest.strip_suffix('>')?)),
        None => (text, None),
    };
    let word = |part: &str| {
        !part.is_empty()
            && !part.starts_with(|ch: char| ch.is_ascii_digit())
            && part
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
    };
    if !name.split('.').all(word) {
        return None;
    }
    match arguments {
        Some(arguments) if TRANSPARENT.contains(&name) => {
            let first = top_level(arguments, b',').next().unwrap_or(arguments.len());
            named(arguments[..first].trim())
        }
        _ => Some(name),
    }
}

/// Source text of the function a variable takes its value from. The grammars count the `await` of
/// `await api.get<User>()` and `await (x).load()` as part of the function.
pub fn called(function: &str) -> String {
    let text = crate::domain::facts::normalize_space(function);
    match text.strip_prefix("await ") {
        Some(callee) => callee.to_owned(),
        None => text,
    }
}

/// The same with the arguments that may tell what the call gives, for a call whose text goes on
/// with `rest` behind the function.
#[cfg(feature = "lang-typescript")]
pub fn called_with(function: &str, rest: &str) -> String {
    let function = called(function);
    match told_arguments(rest) {
        Some(told) => format!("{function}{}{told}", crate::domain::facts::ARGUMENTS_MARK),
        None => function,
    }
}

/// Declared type of the member `key` in the object type `{ key: Type; .. }`.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn member_type<'a>(object: &'a str, key: &str) -> Option<&'a str> {
    let body = object.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut ends: Vec<usize> = (*b";,\n")
        .into_iter()
        .flat_map(|separator| top_level(body, separator))
        .collect();
    ends.sort_unstable();
    let mut start = 0;
    for end in ends.into_iter().chain(std::iter::once(body.len())) {
        let member = body[start..end].trim();
        start = (end + 1).min(body.len());
        let member = member.strip_prefix("readonly ").unwrap_or(member);
        let Some(rest) = member.strip_prefix(key) else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(declared) = rest.strip_prefix('?').unwrap_or(rest).strip_prefix(':') {
            return Some(declared.trim());
        }
    }
    None
}

/// The method `key` of the object type `{ key(row: Row): Page }` as `(row: Row) => Page`.
#[cfg(feature = "lang-typescript")]
pub fn member_function(object: &str, key: &str) -> Option<String> {
    let body = object.trim().strip_prefix('{')?.strip_suffix('}')?;
    let members = split(body, b';').into_iter();
    members
        .flat_map(|member| split(member, b','))
        .find_map(|member| {
            let rest = member.trim().strip_prefix(key)?.trim_start();
            let rest = rest.strip_prefix('?').unwrap_or(rest);
            if !rest.starts_with('(') {
                return None;
            }
            let end = top_level(rest, b':').next().unwrap_or(rest.len());
            let result = rest.get(end + 1..).unwrap_or("void").trim();
            Some(format!("{} => {result}", rest[..end].trim_end()))
        })
}

/// Positions of `wanted` outside brackets and string literals; `=>` is no `=`.
fn top_level(text: &str, wanted: u8) -> impl Iterator<Item = usize> + '_ {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut quote = None;
    // Most types hold no such sign at all, and one byte search tells.
    let last = memchr::memrchr(wanted, bytes).map_or(0, |at| at + 1);
    (0..last).filter(move |&index| {
        let byte = bytes[index];
        if let Some(open) = quote {
            if byte == open {
                quote = None;
            }
            return false;
        }
        let arrow = byte == b'>' && index > 0 && bytes[index - 1] == b'=';
        match byte {
            b'"' | b'\'' | b'`' => quote = Some(byte),
            b'<' | b'(' | b'[' | b'{' => depth += 1,
            b'>' if arrow => {}
            b'>' | b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && byte == wanted && bytes.get(index + 1) != Some(&b'>')
    })
}

/// `text` with every comment outside string literals replaced by a space.
pub fn without_comments(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("//") && !text.contains("/*") {
        return text.into();
    }
    let bytes = text.as_bytes();
    let mut kept = String::with_capacity(text.len());
    let (mut from, mut at) = (0, 0);
    let mut quote = None;
    while at < bytes.len() {
        let end = match (quote, bytes[at], bytes.get(at + 1)) {
            (Some(_), b'\\', _) => {
                at += 2;
                continue;
            }
            (Some(open), byte, _) => {
                if byte == open {
                    quote = None;
                }
                None
            }
            (None, b'"' | b'\'' | b'`', _) => {
                quote = Some(bytes[at]);
                None
            }
            (None, b'/', Some(b'/')) => {
                Some(text[at..].find('\n').map_or(text.len(), |end| at + end))
            }
            (None, b'/', Some(b'*')) => Some(
                text[at + 2..]
                    .find("*/")
                    .map_or(text.len(), |end| at + 2 + end + 2),
            ),
            _ => None,
        };
        let Some(end) = end else {
            at += 1;
            continue;
        };
        kept.push_str(&text[from..at]);
        kept.push(' ');
        (from, at) = (end, end);
    }
    kept.push_str(&text[from..]);
    kept.into()
}

/// The alternatives of a written type besides `null` and `undefined`.
pub fn arms(text: &str) -> Vec<&str> {
    let mut arms = split(text, b'|');
    arms.retain(|arm| !matches!(*arm, "null" | "undefined" | "void" | "never"));
    arms
}

/// Whether a written type names `null` or `undefined` beside other alternatives.
#[cfg(feature = "lang-typescript")]
pub fn is_nullable(text: &str) -> bool {
    split(text, b'|')
        .iter()
        .any(|arm| matches!(*arm, "null" | "undefined"))
}

/// The parts of `A & B`.
#[cfg(feature = "lang-typescript")]
pub fn intersected(text: &str) -> Vec<&str> {
    split(text, b'&')
}

pub fn split(text: &str, separator: u8) -> Vec<&str> {
    let mut start = 0;
    let mut parts = Vec::new();
    for end in top_level(text, separator).chain(std::iter::once(text.len())) {
        parts.push(text[start..end].trim());
        start = (end + 1).min(text.len());
    }
    parts.retain(|part| !part.is_empty());
    parts
}

/// `Store`, `ns.Store` or `Store<T>` without its arguments.
pub fn plain_name(text: &str) -> Option<&str> {
    let name = match text.split_once('<') {
        Some((name, rest)) => {
            let (_, length) = type_parameter_names(rest)?;
            (rest.len() == length + 1).then_some(name)?
        }
        None => text,
    };
    let word = |part: &str| {
        part.starts_with(|ch: char| !ch.is_ascii_digit())
            && part
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
    };
    name.split('.').all(word).then_some(name)
}

#[cfg(feature = "lang-typescript")]
pub fn plain_names<'t>(parts: &[&'t str]) -> Option<Vec<&'t str>> {
    (parts.len() > 1)
        .then(|| parts.iter().map(|part| plain_name(part)).collect())
        .flatten()
}

/// A standard container and the types of what it holds.
#[cfg(feature = "lang-typescript")]
pub enum Container<'t> {
    /// `T[]`, `Array<T>`, `Set<T>` and what else gives one `T` after the other.
    List(&'t str),
    Map(&'t str, &'t str),
    /// `Record<K, V>` and `{ [key: K]: V }`.
    Record(&'t str, &'t str),
    Tuple(Vec<&'t str>),
    /// `{ store: Store }` as written.
    Object(&'t str),
}

/// Reads a written type as a standard container, null alternatives left out.
#[cfg(feature = "lang-typescript")]
pub fn container(text: &str) -> Option<Container<'_>> {
    let arms = arms(text);
    let [value] = arms.as_slice() else {
        return None;
    };
    let value = unwrapped(value);
    if let Some(element) = value.strip_suffix("[]") {
        let element = element.trim_end();
        let inner = unwrapped(element);
        // `() => Store[]` and `keyof Store[]` are no lists.
        let whole = inner.len() < element.len()
            || plain_name(inner).is_some()
            || container(inner).is_some();
        return whole.then_some(Container::List(inner));
    }
    if let Some(body) = value.strip_prefix('[') {
        let body = body.strip_suffix(']')?;
        return (top_level(value, b']').next() == Some(value.len() - 1))
            .then(|| Container::Tuple(split(body, b',')));
    }
    if let Some(body) = value.strip_prefix('{') {
        let member = body.strip_suffix('}')?.trim();
        if !member.starts_with('[') && !member.starts_with("readonly [") {
            return (top_level(value, b'}').next() == Some(value.len() - 1))
                .then_some(Container::Object(value));
        }
        let member = member.strip_prefix("readonly ").unwrap_or(member);
        let member = member.trim_end_matches([';', ',']);
        let close = top_level(member, b']').next()?;
        let key = member.get(1..close)?.split_once(':')?.1.trim();
        let held = member[close + 1..].trim_start().strip_prefix(':')?.trim();
        let single = member.starts_with('[')
            && b";,\n"
                .iter()
                .all(|&end| top_level(held, end).next().is_none());
        return single.then_some(Container::Record(key, held));
    }
    let (name, rest) = value.split_once('<')?;
    let arguments = split(rest.strip_suffix('>')?, b',');
    match (name.trim_end(), arguments.as_slice()) {
        (
            "Array" | "ReadonlyArray" | "Set" | "ReadonlySet" | "Iterable" | "IterableIterator"
            | "AsyncIterable" | "Generator" | "AsyncGenerator",
            [element, ..],
        ) => Some(Container::List(element)),
        ("Map" | "ReadonlyMap" | "WeakMap", [key, held]) => Some(Container::Map(key, held)),
        ("Record", [key, held]) => Some(Container::Record(key, held)),
        _ => None,
    }
}

/// `(readonly T)` without the parentheses and the modifier.
#[cfg(feature = "lang-typescript")]
fn unwrapped(text: &str) -> &str {
    let mut text = text.trim();
    loop {
        let inner = text.strip_prefix("readonly ").or_else(|| {
            (text.starts_with('(') && top_level(text, b')').next() == Some(text.len() - 1))
                .then(|| &text[1..text.len() - 1])
        });
        match inner {
            Some(inner) => text = inner.trim(),
            None => return text,
        }
    }
}

/// The text with a `;` at each line end that separates two members of an object type.
#[cfg(feature = "lang-typescript")]
fn separated(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('{') || !text.contains('\n') {
        return text.into();
    }
    let mut joined = String::with_capacity(text.len());
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let goes_on = joined.is_empty()
            || joined.ends_with([';', ',', '{', '(', '[', '<', '|', '&', ':', '=', '?'])
            || joined.ends_with("=>")
            || line.starts_with(['|', '&', '}', ')', ']', '>', '?', ':', '=']);
        joined.push_str(if goes_on { " " } else { "; " });
        joined.push_str(line);
    }
    joined.into()
}

/// Longest type a fact keeps with its arguments.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const LONGEST_KEPT: usize = 240;

/// A written type as the facts keep it because its name alone does not say everything: a container
/// and `Maybe<Store>`, which may be an alias of its argument.
#[cfg(feature = "lang-typescript")]
pub fn kept_type(text: &str) -> Option<String> {
    let maker = |text: &str| text.starts_with("typeof ") || text.starts_with("new");
    if !text.contains(['[', '<', '{']) && !maker(text) {
        return None;
    }
    let text = crate::domain::facts::normalize_space(&separated(&without_comments(text)));
    let arms = arms(&text);
    let kept = unwrapped(arms.first()?);
    let applied = || {
        let parts = intersected(kept);
        arms.len() == 1
            && (kept.ends_with('>') && plain_name(kept).is_some()
                || made(kept).is_some_and(|made| {
                    // `isCancel: typeof isCancel` is the function itself.
                    plain_name(made).is_some() && made.starts_with(char::is_uppercase)
                })
                || indexed_access(kept).is_some()
                || parts.len() > 1 && parts.iter().any(|part| plain_name(part).is_some()))
    };
    // `{ label: string }` leads to no type of the project.
    let says_nothing = kept.starts_with('{')
        && !kept
            .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')))
            .any(|word| word.starts_with(char::is_uppercase));
    if says_nothing || container(&text).is_none() && !applied() {
        return None;
    }
    (kept.len() <= LONGEST_KEPT)
        .then(|| format!("{}{kept}", crate::domain::facts::FULL_TYPE_PREFIX))
}

#[cfg(feature = "lang-typescript")]
const CONSTRUCTED: [&str; 4] = ["Array", "Set", "Map", "WeakMap"];

/// Whether `const stores: Map<string, Store> = new Map()` keeps its annotation: a standard
/// container built without type arguments does not say what it holds, a call (empty here) says
/// less than any annotation that names a type. What is `fixed` never holds anything but the
/// constructed value; `store: Store = new DiskStore()` may hold every other store later.
#[cfg(feature = "lang-typescript")]
pub fn annotation_says_more(declared: &str, constructed: &str, fixed: bool) -> bool {
    use crate::domain::facts::{FULL_TYPE_PREFIX, TYPESCRIPT_UNION_FIELD_TYPE_PREFIX};
    // `Box` of `new Box<Row>()`, a type of the project that takes arguments.
    let constructed = match constructed.strip_prefix(FULL_TYPE_PREFIX) {
        Some(text) if container(text).is_some() => return false,
        Some(text) => plain_name(text).unwrap_or(text),
        None => constructed,
    };
    let kept = declared.strip_prefix(FULL_TYPE_PREFIX);
    if kept.is_some_and(|kept| constructed.is_empty() || container(kept).is_some())
        || !declared.is_empty() && CONSTRUCTED.contains(&constructed)
    {
        return true;
    }
    if let Some(arms) = declared.strip_prefix(TYPESCRIPT_UNION_FIELD_TYPE_PREFIX) {
        return !fixed && !constructed.is_empty() && arms.split('|').all(|arm| arm != constructed);
    }
    plain_name(kept.unwrap_or(declared)).is_some_and(|name| {
        !VAGUE.contains(&name) && (constructed.is_empty() || !fixed && name != constructed)
    })
}

/// Names that say nothing about the members of a value, or say it about their argument.
#[cfg(feature = "lang-typescript")]
const VAGUE: [&str; 17] = [
    "any",
    "unknown",
    "object",
    "Object",
    "string",
    "number",
    "boolean",
    "void",
    "Readonly",
    "Partial",
    "Required",
    "Pick",
    "Omit",
    "NonNullable",
    "InstanceType",
    "ReturnType",
    "Awaited",
];

/// The type of `new Map<string, Store>()`, read from the constructor's name of `length` bytes on.
/// Where types are written (`typed`), also `Box<Row>` of `new Box<Row>()` and `Box<=row>` of
/// `new Box(row)`, whose arguments may tell what the type parameters of the class are.
#[cfg(feature = "lang-typescript")]
pub fn constructed_type(constructor: &str, length: usize, typed: bool) -> Option<String> {
    let (name, rest) = constructor.split_at(length);
    let standard = CONSTRUCTED.contains(&name);
    if !standard && (!typed || plain_name(name).is_none()) {
        return None;
    }
    if let Some(arguments) = rest.strip_prefix('<') {
        let (_, end) = type_parameter_names(clipped(arguments))?;
        return kept_type(&constructor[..length + 1 + end + 1]);
    }
    let told = told_arguments(rest).filter(|_| !standard)?;
    let told = told.strip_prefix('(')?.strip_suffix(')')?;
    Some(format!(
        "{}{name}<={told}>",
        crate::domain::facts::FULL_TYPE_PREFIX
    ))
}

/// The start of a text in which arguments must end to be kept.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
fn clipped(text: &str) -> &str {
    text.get(..text.floor_char_boundary(LONGEST_KEPT))
        .unwrap_or(text)
}

/// The arguments behind the callee of a call where they may tell what its type parameters are:
/// `<Row>()`, `(rows, '')`. Literals and objects tell nothing.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn told_arguments(rest: &str) -> Option<String> {
    const LONGEST: usize = 120;
    const LITERALS: [&str; 4] = ["true", "false", "null", "undefined"];
    let rest = rest.trim_start();
    if let Some(explicit) = rest.strip_prefix('<') {
        let (_, end) = type_parameter_names(clipped(explicit))?;
        let named = explicit[..end].contains(char::is_uppercase);
        return named.then(|| {
            let explicit = crate::domain::facts::normalize_space(&explicit[..end]);
            format!("<{explicit}>()")
        });
    }
    let mut kept = String::new();
    let mut depth = 0_usize;
    let mut signs = rest.strip_prefix('(').map(|_| rest.chars())?;
    while let Some(sign) = signs.next() {
        match sign {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '"' | '\'' => {
                // What a literal says does not matter.
                kept.push_str("''");
                while signs.next().filter(|&next| next != '\\')? != sign {}
                continue;
            }
            '_' | '$' | '.' | ',' | '!' | '?' | ':' | '=' | '>' => {}
            _ if sign.is_alphanumeric() => {}
            _ if sign.is_whitespace() => {
                if !kept.ends_with([' ', '(']) {
                    kept.push(' ');
                }
                continue;
            }
            _ => return None,
        }
        kept.push(sign);
        if kept.len() > LONGEST {
            return None;
        }
        if depth == 0 {
            let mut words =
                kept.split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')));
            let tells = words.any(|word| {
                !LITERALS.contains(&word) && word.starts_with(|ch: char| !ch.is_ascii_digit())
            });
            return tells.then_some(kept);
        }
    }
    None
}

/// The expressions whose value `a || b`, `a ?? b`, `test ? a : b` and `a ??= b` can give, the
/// right side of `a = b`, or the expression itself.
#[cfg(feature = "lang-typescript")]
pub fn alternatives(expression: &str) -> Vec<&str> {
    let bytes = expression.as_bytes();
    let is = |at: usize, byte: u8| bytes.get(at) == Some(&byte);
    let assigned = top_level(expression, b'=').find(|&at| {
        !is(at + 1, b'=') && at > 0 && !matches!(bytes[at - 1], b'=' | b'!' | b'<' | b'>')
    });
    if let Some(at) = assigned {
        let mut sides = alternatives(expression[at + 1..].trim());
        if matches!(bytes[at - 1], b'?' | b'|') {
            sides.insert(0, expression[..at - 2].trim());
        }
        return sides;
    }
    let test = top_level(expression, b'?')
        .find(|&at| !is(at + 1, b'.') && !is(at + 1, b'?') && !is(at.wrapping_sub(1), b'?'));
    if let Some(test) = test {
        let arms = &expression[test + 1..];
        let Some(colon) = top_level(arms, b':').next() else {
            return vec![expression];
        };
        let mut sides = alternatives(arms[..colon].trim());
        sides.extend(alternatives(arms[colon + 1..].trim()));
        return sides;
    }
    split(expression, b'|')
        .into_iter()
        .flat_map(|side| {
            let marks: Vec<usize> = top_level(side, b'?')
                .filter(|&at| side.as_bytes().get(at + 1) == Some(&b'?'))
                .collect();
            let mut start = 0;
            let mut sides = Vec::new();
            for mark in marks {
                sides.push(side[start..mark].trim());
                start = mark + 2;
            }
            sides.push(side[start..].trim());
            sides
        })
        .collect()
}

/// Start of the type in `value as Type`.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn cast(expression: &str) -> Option<usize> {
    const WORD: &str = " as ";
    let at = top_level(expression, b' ')
        .filter(|&at| expression[at..].starts_with(WORD))
        .last()?;
    Some(at + WORD.len())
}

/// An alias declaration up to its first object type. One that is the last argument of a type
/// leaves the type whole: `type Watcher = Emitter<{..}>`.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn alias_header(declaration: &str) -> String {
    let text = declaration.trim_end_matches([';', ' ']);
    // `type A = | B | C` over several lines.
    if let Some((name, value)) = text.split_once("= |") {
        return alias_header(&format!("{name}={value}"));
    }
    // `type Handler<E = {}> = ..`: the braces of the type parameters open nothing.
    let parameters = text
        .find('<')
        .filter(|&start| !text[..start].contains(['=', '{']))
        .and_then(|start| Some(start + 1 + type_parameter_names(&text[start + 1..])?.1))
        .unwrap_or(0);
    let Some(open) = text[parameters..].find('{').map(|at| at + parameters) else {
        return text.to_owned();
    };
    let head = &text[..open];
    let closing = text.len() - text.trim_end_matches('>').len();
    let whole = closing > 0
        && text[..text.len() - closing].trim_end().ends_with('}')
        && alias_value(&format!("{head}{}", ">".repeat(closing)))
            .and_then(plain_name)
            .is_some();
    if whole {
        format!("{head}{{..}}{}", ">".repeat(closing))
    } else {
        head.trim_end().trim_end_matches('=').trim_end().to_owned()
    }
}

/// What `type A = B` writes behind the sign.
pub fn alias_value(declaration: &str) -> Option<&str> {
    let equals = top_level(declaration, b'=').next()?;
    Some(declaration[equals + 1..].trim().trim_end_matches(';'))
}

/// The type that a function proves by `x is Store` in its signature, or only where it returns at
/// all: `asserts x is Store`.
#[cfg(feature = "lang-typescript")]
pub fn predicate(signature: &str) -> Option<(bool, &str)> {
    let colon = top_level(signature, b':').last()?;
    let result = signature[colon + 1..].trim();
    let (asserts, result) = match result.strip_prefix("asserts ") {
        Some(rest) => (true, rest),
        None => (false, result),
    };
    let (subject, declared) = result.split_once(" is ")?;
    let declared = top_level_arrow(declared).map_or(declared, |end| &declared[..end]);
    plain_name(subject).map(|_| {
        (
            asserts,
            declared.trim().trim_end_matches(['{', ';']).trim_end(),
        )
    })
}

/// Start of the ` => value` behind a declared result.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
fn top_level_arrow(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    text.bytes().enumerate().find_map(|(at, byte)| {
        match byte {
            b'<' | b'(' | b'[' | b'{' => depth += 1,
            b'>' if !text[..at].ends_with('=') => depth = depth.saturating_sub(1),
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'=' if depth == 0 && text[at..].starts_with("=>") => return Some(at),
            _ => {}
        }
        None
    })
}

/// A field type of literals only, `'disk'` or `'disk'|true`, short enough to keep.
#[cfg(feature = "lang-typescript")]
pub fn literal_type(text: &str) -> Option<String> {
    const LONGEST: usize = 48;
    let literal = |part: &str| {
        let quoted = part.len() > 2
            && part.starts_with(['"', '\''])
            && part.ends_with(['"', '\''])
            && !part[1..part.len() - 1].contains(['"', '\'', '\\', '|', '\n']);
        if quoted {
            return Some(format!("'{}'", &part[1..part.len() - 1]));
        }
        matches!(part, "true" | "false").then(|| part.to_owned())
    };
    let literals: Option<Vec<String>> = arms(text).into_iter().map(literal).collect();
    let text = literals.filter(|literals| !literals.is_empty())?.join("|");
    (text.len() <= LONGEST).then_some(text)
}

/// The arms of a union as `A|B`; one that has no name (`Row[]`, `"a"`, `() => void`) is `object`.
/// `None` where no arm has one.
pub fn arm_names(arms: &[&str]) -> Option<String> {
    if arms.len() < 2 {
        return None;
    }
    let names: Vec<Option<&str>> = arms.iter().map(|arm| plain_name(arm)).collect();
    names.iter().flatten().next()?;
    let names: Vec<&str> = names
        .into_iter()
        .map(|name| name.unwrap_or("object"))
        .collect();
    Some(names.join("|"))
}

/// The arms of `type A = B | C<D>`.
pub fn union_alias(declaration: &str) -> Option<String> {
    let value = crate::domain::facts::normalize_space(alias_value(declaration)?);
    arm_names(&arms(&value))
}

/// Type parameters of `interface Route<T, E extends Env = Env>`: `T` and `E`, none without a
/// list. `None` for a clipped list.
pub fn type_parameters(signature: &str) -> Option<Vec<&str>> {
    match signature.split_once('<') {
        Some((head, list)) if !head.contains(" extends ") => {
            type_parameter_names(list).map(|(names, _)| names)
        }
        _ => Some(Vec::new()),
    }
}

/// Names of the type parameters of a declaration, their list as written and what follows it.
#[cfg(feature = "lang-typescript")]
pub fn declared_parameters(signature: &str) -> Option<(Vec<&str>, &str, &str)> {
    let (head, list) = signature.split_once('<')?;
    // `type Rows = List<Row>` and `class Rows implements List<Row>` name an argument there,
    // `const all = <T>(rows: T[]) => ..` a parameter.
    let value = head.rsplit_once('=').map_or("", |(_, value)| value.trim());
    if head.contains(['(', ':'])
        || [" extends ", " implements "]
            .iter()
            .any(|word| head.contains(word))
        || !matches!(value, "" | "async")
    {
        return None;
    }
    let (names, end) = type_parameter_names(list)?;
    Some((names, &list[..end], &list[end + 1..]))
}

/// The types that a class or interface extends or implements, as written.
#[cfg(feature = "lang-typescript")]
pub fn heritage(signature: &str) -> Vec<&str> {
    const WORDS: [&str; 2] = [" extends ", " implements "];
    let clause = |at: usize| {
        let word = WORDS
            .iter()
            .find(|word| signature[at..].starts_with(**word))?;
        Some((at, at + word.len()))
    };
    let clauses: Vec<(usize, usize)> = top_level(signature, b' ').filter_map(clause).collect();
    let ends = clauses.iter().skip(1).map(|clause| clause.0);
    clauses
        .iter()
        .zip(ends.chain(std::iter::once(signature.len())))
        .flat_map(|(&(_, start), end)| {
            split(signature[start..end].trim_end_matches(['{', ' ']), b',')
        })
        .collect()
}

/// `Row` of `new (id: number) => Row` and of `typeof Row`, whose value makes objects.
#[cfg(feature = "lang-typescript")]
pub fn made(text: &str) -> Option<&str> {
    if let Some(class) = text.strip_prefix("typeof ") {
        return plain_name(class);
    }
    let text = text.strip_prefix("abstract ").unwrap_or(text);
    text.strip_prefix("new")
        .filter(|rest| rest.starts_with([' ', '(']))?;
    top_level_arrow(text).map(|arrow| text[arrow + 2..].trim())
}

/// `Page` and `rows` of `Page['rows']`.
#[cfg(feature = "lang-typescript")]
pub fn indexed_access(text: &str) -> Option<(&str, &str)> {
    let (owner, key) = text.strip_suffix(']')?.rsplit_once('[')?;
    let key = key.trim();
    let key = ['\'', '"']
        .iter()
        .find_map(|&mark| key.strip_prefix(mark)?.strip_suffix(mark))?;
    (plain_name(owner).is_some() && plain_name(key).is_some()).then_some((owner, key))
}

/// Whether a callback of the list method takes one element after the other.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn visits(method: &str) -> bool {
    matches!(
        method,
        "forEach"
            | "map"
            | "filter"
            | "some"
            | "every"
            | "find"
            | "findIndex"
            | "findLast"
            | "findLastIndex"
            | "flatMap"
    )
}

/// `Props` of `React.FC<Props>`, a function that takes them.
#[cfg(feature = "lang-typescript")]
pub fn component_props(text: &str) -> Option<&str> {
    const COMPONENTS: [&str; 3] = ["FC", "FunctionComponent", "VFC"];
    let (name, props) = text.split_once('<')?;
    let name = name.strip_prefix("React.").unwrap_or(name);
    COMPONENTS
        .contains(&name)
        .then(|| props.strip_suffix('>'))?
}

/// `(row: Row) => void | Promise<void>` as a binding keeps it.
#[cfg(feature = "lang-typescript")]
pub fn kept_function(text: &str) -> Option<String> {
    (text.len() <= LONGEST_KEPT && function_type(text).is_some()).then(|| text.to_owned())
}

/// The parameters, in brackets, and the result of `(row: Row) => Page`.
#[cfg(feature = "lang-typescript")]
pub fn function_type(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let arrow = text.starts_with('(').then(|| top_level_arrow(text))??;
    Some((text[..arrow].trim_end(), text[arrow + 2..].trim()))
}

/// What `T extends Row & Named = Row` lets a value of the type parameter `name` be, empty without
/// a bound. `None` where the declaration has no such parameter.
#[cfg(feature = "lang-typescript")]
pub fn type_parameter_bound<'t>(signature: &'t str, name: &str) -> Option<&'t str> {
    let (names, list, _) = declared_parameters(signature)?;
    if !names.contains(&name) {
        return None;
    }
    split(list, b',').into_iter().find_map(|part| {
        let part = ["const ", "in ", "out "]
            .iter()
            .fold(part, |part, modifier| {
                part.strip_prefix(modifier).unwrap_or(part)
            });
        let rest = part.strip_prefix(name)?;
        let bound = match rest.strip_prefix(" extends ") {
            Some(bound) => bound,
            None if rest.trim_start().is_empty() || rest.trim_start().starts_with('=') => "",
            None => return None,
        };
        let end = top_level(bound, b'=').next().unwrap_or(bound.len());
        Some(bound[..end].trim())
    })
}

/// Parameter and value of the callback `row => row.next()` or `(row: Row) => { return make() }`;
/// an empty parameter for `() => make()`. `None` for a longer body or list.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn callback_value(callback: &str) -> Option<(&str, &str)> {
    let callback = callback.trim();
    let callback = callback.strip_prefix("async ").unwrap_or(callback);
    let (parameter, mut value) = match callback.strip_prefix("function") {
        Some(function) => {
            let function = function.trim_start();
            let close = top_level(function, b')')
                .next()
                .filter(|_| function.starts_with('('))?;
            (&function[..=close], function[close + 1..].trim())
        }
        None => {
            let arrow = top_level_arrow(callback)?;
            (callback[..arrow].trim(), callback[arrow + 2..].trim())
        }
    };
    let parameter = match parameter.strip_prefix('(') {
        Some(list) => split(list.strip_suffix(')')?, b',')
            .first()
            .copied()
            .unwrap_or(""),
        None => parameter,
    };
    let parameter = split(parameter, b':')
        .first()
        .map_or("", |name| name.trim_end_matches('?'));
    if let Some(body) = value.strip_prefix('{') {
        let body = body.strip_suffix('}')?.trim().strip_prefix("return ")?;
        value = body.trim_end().trim_end_matches(';');
        if value.contains([';', '\n']) {
            return None;
        }
    }
    let plain = parameter
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'));
    (plain && !value.is_empty()).then_some((parameter, value.trim_start_matches("await ")))
}

/// The argument in `rows.map(row => row.next())` or `Object.values(this.rows)` that says what the
/// call gives, as a step of a chain keeps it: without spaces, commas or literals.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn telling_argument(method: &str, argument: &str) -> Option<String> {
    const LONGEST: usize = 60;
    let callback = matches!(method, "map" | "flatMap" | "then");
    if !callback && !matches!(method, "values" | "all") || argument.len() > 2 * LONGEST {
        return None;
    }
    let argument = if callback {
        let (parameter, value) = callback_value(argument)?;
        format!("{parameter}=>{value}")
    } else {
        argument.to_owned()
    };
    // `new Row()` keeps its space; `row as Row` is more than a chain of names.
    let mut kept = String::with_capacity(argument.len());
    for word in argument.split_whitespace() {
        let glued = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$');
        if kept.ends_with(glued) && word.starts_with(glued) {
            if !kept.ends_with("new") {
                return None;
            }
            kept.push(' ');
        }
        kept.push_str(word);
    }
    let plain = |ch: char| ch.is_alphanumeric() || "_$.()!?=> ".contains(ch);
    (!kept.is_empty()
        && kept.len() <= LONGEST
        && kept.chars().all(plain)
        && kept.contains("=>") == callback)
        .then_some(kept)
}

/// Names of the type parameters behind an opened `<` and the length of the list.
pub fn type_parameter_names(list: &str) -> Option<(Vec<&str>, usize)> {
    let mut names = Vec::new();
    let mut depth = 0usize;
    let mut quote = None;
    let mut start = 0;
    let mut previous = ' ';
    for (index, ch) in list.char_indices() {
        let ends = depth == 0 && (ch == ',' || ch == '>' && previous != '=');
        match (quote, ch) {
            (Some(open), _) => {
                if ch == open && previous != '\\' {
                    quote = None;
                }
            }
            (None, '"' | '\'' | '`') => quote = Some(ch),
            (None, _) if ends => {
                let name = list[start..index]
                    .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')))
                    .find(|word| !matches!(*word, "" | "const" | "in" | "out"));
                names.extend(name);
                if ch == '>' {
                    return Some((names, index));
                }
                start = index + 1;
            }
            (None, '<' | '(' | '[' | '{') => depth += 1,
            (None, '>') if previous == '=' => {}
            (None, '>' | ')' | ']' | '}') => depth = depth.checked_sub(1)?,
            _ => {}
        }
        previous = ch;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::alias_targets;

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn bounds_belong_to_parameters_and_never_to_arguments() {
        for (signature, expected) in [
            ("function all<K, T extends Row>(x: T)", Some("Row")),
            (
                "class Box<in T extends Row & Named = Row>",
                Some("Row & Named"),
            ),
            ("const all = async <T extends Row>(x: T) => x", Some("Row")),
            ("run<T>(x: T): void", Some("")),
            ("type Box<T = Row> = List<T>", Some("")),
            ("type Rows = List<T>", None),
            ("class Rows implements List<T>", None),
            ("class Rows extends List<T>", None),
            ("const rows: List<T>", None),
            ("function all(x: List<T>)", None),
            ("function all<Tree>(x: T)", None),
        ] {
            assert_eq!(
                super::type_parameter_bound(signature, "T"),
                expected,
                "{signature}"
            );
        }
    }

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn callbacks_keep_what_they_give_back() {
        for (method, argument, expected) in [
            ("map", "(row) => row.next()", Some("row=>row.next()")),
            (
                "map",
                "(row: Row, at) => { return row.next(); }",
                Some("row=>row.next()"),
            ),
            (
                "then",
                "function (row) { return row.next() }",
                Some("row=>row.next()"),
            ),
            (
                "map",
                "async (row) => await load(row.id)",
                Some("row=>load(row.id)"),
            ),
            ("map", "() => new Row()", Some("=>new Row()")),
            ("values", "this.rows", Some("this.rows")),
            ("map", "(row) => { log(row); return row }", None),
            ("map", "(row) => row as Cell", None),
            ("map", "(row) => ({ row })", None),
            ("map", "({ row }) => row", None),
            ("map", "toRow", None),
            ("forEach", "(row) => row.run()", None),
        ] {
            assert_eq!(
                super::telling_argument(method, argument).as_deref(),
                expected,
                "{argument}"
            );
        }
        // Cut and mutated text ends.
        let source = "async function (row: Row<'a'>) { return row.next(`)`)[0]; } => {";
        for end in 0..source.len() {
            for insert in ["", "(", ")", "}", "=>", "'", "é"] {
                let _ = super::telling_argument("map", &format!("{}{insert}", &source[..end]));
                let _ =
                    super::type_parameter_bound(&format!("f<{}{insert}", &source[..end]), "row");
            }
        }
    }

    #[test]
    fn aliases_name_the_types_they_stand_for() {
        for (signature, expected) in [
            ("type A = B", vec!["B"]),
            ("type A<T = Default> = ns.B<T>;", vec!["ns.B"]),
            ("type A = Omit<Readonly<B>, 'x' | 'y'>", vec!["B"]),
            ("type A = B & C<D | E> & { x: 1 }", vec!["B", "C"]),
            ("type A = B | C", vec![]),
            ("type A = (x: B) => C", vec![]),
            ("type A = B[]", vec![]),
            ("type A = T extends B ? C : D", vec![]),
            ("type A = typeof b", vec![]),
            ("type A = B['x']", vec![]),
            ("type A", vec![]),
        ] {
            assert_eq!(alias_targets(signature), expected, "{signature}");
        }
    }
}
