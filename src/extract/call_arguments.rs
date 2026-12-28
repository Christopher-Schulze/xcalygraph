//! The form of the arguments of a call in Java, C#, Kotlin, Scala and Groovy: what the text alone tells about their types. The
//! resolver tells overloads apart by them (`crate::resolve::overloads`).

use crate::domain::facts::{Facts, NO_BYTE, RefKind, SourceIdentity, SourceIdentityKind};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;

/// More arguments than any overload needs to be told apart.
const ARGUMENTS: usize = 8;

/// Adds one file-level identity with a line `byte<TAB>form,form` per call that has a telling
/// argument: `=String` for a known type (`=?[]` for some array), `@row.name()` for a path of
/// variables, fields and calls, `null`, `->` for a lambda or method reference and `?` for
/// anything else. `name:` in front of a form is the parameter that a named argument picks.
pub(super) fn add(file_type: FileType, source: &str, facts: &mut Facts) {
    let form = match file_type {
        FileType::CSharp => csharp_form,
        FileType::Kotlin | FileType::Scala | FileType::Groovy => kotlin_form,
        _ => form,
    };
    // `rows.each(1) { row -> }` passes the lambda behind the brackets as the last argument.
    let trailing = matches!(file_type, FileType::Kotlin | FileType::Groovy);
    let (mut lines, mut chains) = (String::new(), String::new());
    let arrays = array_names(source);
    for reference in &mut facts.refs {
        if reference.kind != RefKind::Call
            || reference.byte == NO_BYTE
            || usize::from(reference.arity) > ARGUMENTS
        {
            continue;
        }
        let rest = source.get(reference.byte as usize..);
        if let Some(next) = rest.and_then(|rest| next_call(rest, &reference.name)) {
            let call = reference.byte as usize + next;
            chains.push_str(&format!("{call}\t{}\n", reference.byte));
        }
        // Neither the body of `class Own : Row(1) {` nor the next line is an argument.
        if trailing
            && !reference.name.starts_with(char::is_uppercase)
            && rest
                .and_then(|rest| opening(rest, &reference.name))
                .is_some_and(takes_block)
        {
            reference.arity += 1;
        }
        if reference.arity == 0 {
            continue;
        }
        let forms = rest
            .and_then(|rest| opening(rest, &reference.name))
            .and_then(|rest| arguments(rest, form));
        let mut forms = match forms {
            Some(forms) => forms,
            None if trailing && reference.arity == 1 => vec!["->".to_owned()],
            None => continue,
        };
        if trailing && forms.len() + 1 == usize::from(reference.arity) {
            forms.push("->".to_owned());
        }
        for form in &mut forms {
            // Bindings keep the element type of an array only.
            let name = form
                .strip_prefix('@')
                .and_then(|path| path.rsplit('.').next());
            if name.is_some_and(|name| arrays.contains(name)) {
                "=?[]".clone_into(form);
            }
        }
        if forms.len() != usize::from(reference.arity) || forms.iter().all(|form| form == "?") {
            continue;
        }
        lines.push_str(&reference.byte.to_string());
        lines.push('\t');
        lines.push_str(&forms.join(","));
        lines.push('\n');
    }
    push(facts, SourceIdentityKind::CallArguments, lines);
    push(facts, SourceIdentityKind::CallChains, chains);
}

/// Where the name behind `name(..)` starts: `to` of `bind(row).to(..)`.
fn next_call(text: &str, name: &str) -> Option<usize> {
    let inside = opening(text, name)?;
    let behind = inside[group_end(inside)?..].trim_start();
    let behind = behind.trim_start_matches(['?', '!']).strip_prefix('.')?;
    let mut behind = behind.trim_start();
    if behind.starts_with('<') {
        behind = behind[group(behind)?..].trim_start();
    }
    let end = behind.find(|ch| !is_word(ch)).unwrap_or(behind.len());
    let called = behind[end..].trim_start().starts_with(['(', '<', '{']);
    (end > 0 && called).then_some(text.len() - behind.len())
}

fn push(facts: &mut Facts, kind: SourceIdentityKind, lines: String) {
    if lines.is_empty() {
        return;
    }
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    identities.push(SourceIdentity {
        kind,
        index: 0,
        identity: lines,
    });
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

/// Adds one file-level identity with a line `start<TAB>end<TAB>first<TAB>last<TAB>class` per
/// anonymous class: bytes and lines of its body and the class or interface behind `new`.
pub(super) fn add_bodies(source: &str, facts: &mut Facts) {
    let mut lines = String::new();
    for reference in &facts.refs {
        let made = reference.kind == RefKind::Call
            && reference.byte != NO_BYTE
            && reference.name.starts_with(char::is_uppercase);
        let Some(text) = made
            .then(|| source.get(reference.byte as usize..))
            .flatten()
        else {
            continue;
        };
        let behind_new = text.starts_with("new ")
            || source[..reference.byte as usize]
                .trim_end()
                .ends_with("new");
        let Some(inside) = behind_new.then(|| opening(text, &reference.name)).flatten() else {
            continue;
        };
        let Some(body) = group_end(inside).map(|end| inside[end..].trim_start()) else {
            continue;
        };
        let start = source.len() - body.len();
        if let Some(length) = body.starts_with('{').then(|| brackets(body)).flatten() {
            let breaks = |text: &str| memchr::memchr_iter(b'\n', text.as_bytes()).count();
            let first = reference.line as usize + breaks(&text[..text.len() - body.len()]);
            let last = first + breaks(&body[..length]);
            let (end, name) = (start + length, &reference.name);
            lines.push_str(&format!("{start}\t{end}\t{first}\t{last}\t{name}\n"));
        }
    }
    push(facts, SourceIdentityKind::AnonymousBodies, lines);
}

/// Names that a declaration of the file makes an array: `int[] a`, `int a[]`, `int... a`.
fn array_names(source: &str) -> FastSet<&str> {
    let mut names = FastSet::default();
    let word_at = |text: &'_ str| text.find(|ch| !is_word(ch)).unwrap_or(text.len());
    for mark in ["[]", "..."] {
        for (at, _) in source.match_indices(mark) {
            let behind = source[at + mark.len()..].trim_start();
            names.insert(&behind[..word_at(behind)]);
            let before = source[..at].trim_end();
            let start = before.rfind(|ch| !is_word(ch)).map_or(0, |at| at + 1);
            // `int a[] =`, no name behind.
            if behind.starts_with(['=', ';', ',', ')']) {
                names.insert(&before[start..]);
            }
        }
    }
    names
}

/// The text behind the `(` of the call `name(...)` or `name<T>(...)`.
fn opening<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(at) = text[from..].find(name) {
        let start = from + at;
        from = start + name.len();
        let inside = text[..start].chars().next_back().is_some_and(is_word)
            || text[from..].chars().next().is_some_and(is_word);
        let rest = text[from..].trim_start();
        if inside {
            continue;
        }
        let rest = if rest.starts_with('<') {
            &rest[group(rest)?..]
        } else {
            rest
        };
        if let Some(rest) = rest.trim_start().strip_prefix('(') {
            return Some(rest);
        }
        // Only the receiver may stand in front of the name.
        if from > 400 {
            return None;
        }
    }
    None
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$')
}

/// The length of the bracketed text at the start, `<...>` included, strings skipped.
fn group(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            b'"' | b'\'' => {
                at += string(&text[at..])?;
                continue;
            }
            b';' => return None,
            _ => {}
        }
        at += 1;
    }
    None
}

/// The length of the string or character literal at the start.
fn string(text: &str) -> Option<usize> {
    if let Some(rest) = text.strip_prefix("\"\"\"") {
        return Some(rest.find("\"\"\"")? + 6);
    }
    let bytes = text.as_bytes();
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 1,
            b'\n' => return None,
            byte if byte == bytes[0] => return Some(at + 1),
            _ => {}
        }
        at += 1;
    }
    None
}

/// Whether a block follows the arguments on the same line: `rows.fold(1) { a, b -> a }`.
fn takes_block(inside: &str) -> bool {
    let Some(end) = group_end(inside) else {
        return false;
    };
    inside[end..]
        .trim_start_matches([' ', '\t'])
        .starts_with('{')
}

/// The end of the text whose opening parenthesis stands in front of it.
fn group_end(inside: &str) -> Option<usize> {
    let bytes = inside.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        at += match bytes[at] {
            b')' => return Some(at + 1),
            b'"' | b'\'' => string(&inside[at..])?,
            b'(' | b'[' | b'{' => brackets(&inside[at..])?,
            b'/' if bytes.get(at + 1) == Some(&b'/') => memchr::memchr(b'\n', &bytes[at..])?,
            _ => 1,
        };
    }
    None
}

/// The forms of the arguments up to the closing parenthesis.
fn arguments(text: &str, form: fn(&str) -> String) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let mut forms = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' | b'\'' => {
                at += string(&text[at..])?;
                continue;
            }
            b'(' | b'[' | b'{' => {
                at += brackets(&text[at..])?;
                continue;
            }
            // `new HashMap<String, Row>()`; a comparison has a space or a name in lower case.
            b'<' if at > 0 && text[..at].ends_with(is_word) && is_generic(&text[..at]) => {
                at += group(&text[at..])?;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                at += memchr::memchr(b'\n', &bytes[at..])?;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at += text[at..].find("*/")? + 2;
                continue;
            }
            b',' => {
                forms.push(form(&text[start..at]));
                start = at + 1;
            }
            b')' => {
                forms.push(form(&text[start..at]));
                return Some(forms);
            }
            b';' => return None,
            _ => {}
        }
        if forms.len() > ARGUMENTS {
            return None;
        }
        at += 1;
    }
    None
}

/// Whether the word that ends the text is written like a type.
fn is_generic(text: &str) -> bool {
    let start = text.rfind(|ch| !is_word(ch)).map_or(0, |at| at + 1);
    text[start..].starts_with(char::is_uppercase)
}

/// The length of the round, square or curly brackets at the start.
fn brackets(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            b'"' | b'\'' => {
                at += string(&text[at..])?;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                at += memchr::memchr(b'\n', &bytes[at..])?;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at += text[at..].find("*/")? + 2;
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// Whether `+` joins the text with a string literal: `count + " rows"`.
fn joins_string(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut joined, mut literal) = (false, false);
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => literal = true,
            b'+' => joined = true,
            b'?' | b'=' | b'<' | b'>' | b'&' | b'|' => return false,
            _ => {}
        }
        let length = match bytes[at] {
            b'"' | b'\'' => string(&text[at..]),
            b'(' | b'[' | b'{' => brackets(&text[at..]),
            _ => Some(1),
        };
        let Some(length) = length else {
            return false;
        };
        at += length;
    }
    joined && literal
}

/// `row.cells().size()` of `row.cells(a, b).size()`: names and calls joined by dots.
fn path(text: &str) -> Option<String> {
    let mut path = String::new();
    let mut rest = text;
    loop {
        let end = rest.find(|ch| !is_word(ch)).unwrap_or(rest.len());
        if end == 0 || rest.starts_with(|ch: char| ch.is_ascii_digit()) {
            return None;
        }
        path.push_str(&rest[..end]);
        rest = rest[end..].trim_start();
        if rest.starts_with('(') {
            path.push_str("()");
            rest = rest[brackets(rest)?..].trim_start();
        }
        if rest.is_empty() {
            return Some(path);
        }
        rest = rest.strip_prefix('.')?.trim_start();
        path.push('.');
    }
}

/// The forms that Kotlin, Scala and Groovy write differently, in the words of [`form`].
pub(crate) fn kotlin_form(argument: &str) -> String {
    let text = argument.trim().trim_end_matches("!!").trim_end();
    let first = &text[..text.find(|ch| !is_word(ch)).unwrap_or(text.len())];
    let rest = text[first.len()..].trim_start();
    let known = |name: &str| format!("={name}");
    // `name = value`, and `name: value` of Groovy, which fills a map.
    if let Some(value) = rest.strip_prefix('=')
        && !first.is_empty()
        && !value.starts_with(['=', '>'])
    {
        return format!("{first}:{}", kotlin_form(value));
    }
    if rest.starts_with(':') && !rest.starts_with("::")
        || matches!(
            first,
            "if" | "when" | "try" | "object" | "return" | "throw" | "match" | "await"
        )
    {
        return "?".to_owned();
    }
    if text.starts_with('{') || first == "fun" || text.contains("=>") {
        return "->".to_owned();
    }
    if let Some((_, written)) = text.rsplit_once(" as ") {
        let name = written.split(['<', '[']).next().unwrap_or_default().trim();
        let name = name.trim_end_matches('?');
        return if !name.is_empty() && name.chars().all(|ch| is_word(ch) || ch == '.') {
            known(jvm_type(name.rsplit('.').next().unwrap_or(name)))
        } else {
            "?".to_owned()
        };
    }
    let quoted = ["\"", "s\"", "f\"", "'"]
        .iter()
        .any(|mark| text.starts_with(mark));
    if quoted {
        let one = text.ends_with(['"', '\'']) && !text[1..text.len().max(2) - 1].contains("\" ");
        let trimmed = text.ends_with(".trimIndent()")
            || text.ends_with(".trimMargin()")
            || text.ends_with(".stripMargin");
        return if one && !text.contains(['?', '=']) || trimmed && text.starts_with("\"\"\"") {
            // `'a'` is a character except in Groovy, where nothing takes one.
            if text.starts_with('\'') && text.chars().count() == 3 {
                known("char")
            } else {
                known("String")
            }
        } else {
            "?".to_owned()
        };
    }
    // `Row::class`, `Row::class.java`, `Row::class.asTypeName()`
    if let Some((class, behind)) = text.split_once("::class") {
        if class.contains(|ch: char| !(is_word(ch) || ch == '.')) {
            return "?".to_owned();
        }
        let (kind, steps) = match behind
            .strip_prefix(".javaObjectType")
            .or_else(|| behind.strip_prefix(".java"))
        {
            Some(steps) if !steps.starts_with(is_word) => ("Class", steps),
            _ => ("KClass", behind),
        };
        return match steps.trim_start().strip_prefix('.') {
            None if steps.trim().is_empty() => known(kind),
            Some(steps) => {
                path(steps.trim_start()).map_or("?".to_owned(), |steps| format!("@{kind}.{steps}"))
            }
            None => "?".to_owned(),
        };
    }
    if first == "classOf" && rest.starts_with('[') && brackets(rest) == Some(rest.len()) {
        return known("Class");
    }
    if text.contains("::") {
        return "->".to_owned();
    }
    if text.contains("?:")
        || text.contains("?.")
        || text.contains(" is ")
        || text.contains(['!', '*'])
    {
        return "?".to_owned();
    }
    let collection = match first {
        "listOf" | "mutableListOf" | "emptyList" | "listOfNotNull" | "arrayListOf" => "List",
        "setOf" | "mutableSetOf" | "emptySet" | "hashSetOf" | "linkedSetOf" => "Set",
        "mapOf" | "mutableMapOf" | "emptyMap" | "hashMapOf" | "linkedMapOf" => "Map",
        _ => "",
    };
    if !collection.is_empty() {
        let behind = if rest.starts_with('<') {
            group(rest).map_or("", |end| &rest[end..])
        } else {
            rest
        };
        let whole = behind.starts_with('(') && brackets(behind) == Some(behind.len());
        return if whole {
            known(collection)
        } else {
            "?".to_owned()
        };
    }
    if text.ends_with("joinToString()") {
        return known("String");
    }
    form(text)
}

/// The basic types of Kotlin, Scala and Groovy in the words that all languages share here.
pub(crate) fn jvm_type(name: &str) -> &str {
    match name {
        "Int" => "int",
        "Long" => "long",
        "Short" => "short",
        "Byte" => "byte",
        "Char" => "char",
        "Float" => "float",
        "Double" => "double",
        "Boolean" => "boolean",
        "Any" | "AnyRef" => "Object",
        "Seq" => "List",
        _ => name,
    }
}

/// The forms that C# writes differently, in the words of [`form`].
fn csharp_form(argument: &str) -> String {
    let text = argument.trim();
    let first = &text[..text.find(|ch| !is_word(ch)).unwrap_or(text.len())];
    let rest = text[first.len()..].trim_start();
    let known = |name: &str| format!("={name}");
    // `name: value` may stand for any parameter, `out row` passes no value.
    if rest.starts_with(':') && !rest.starts_with("::")
        || matches!(first, "out" | "ref" | "in" | "await" | "switch" | "from")
    {
        return "?".to_owned();
    }
    if first == "delegate" {
        return "->".to_owned();
    }
    if let Some(arrow) = text.find("=>") {
        let head = text[..arrow]
            .trim()
            .trim_start_matches("static ")
            .trim_start_matches("async ")
            .trim();
        let list = head.starts_with('(') && brackets(head) == Some(head.len());
        if list || !head.is_empty() && head.chars().all(is_word) {
            return "->".to_owned();
        }
        return "?".to_owned();
    }
    if text.contains("??") || text.contains(" is ") || text.contains('!') {
        return "?".to_owned();
    }
    if text.starts_with("$\"") || text.starts_with("@\"") || text.starts_with("$@\"") {
        return known("String");
    }
    if first == "nameof" && rest.starts_with('(') && brackets(rest) == Some(rest.len()) {
        return known("String");
    }
    if first == "typeof" && rest.starts_with('(') && brackets(rest) == Some(rest.len()) {
        return known("Type");
    }
    if let Some((_, written)) = text.rsplit_once(" as ") {
        let name = written.split('<').next().unwrap_or_default().trim();
        return if name.chars().all(|ch| is_word(ch) || ch == '.') {
            known(csharp_type(name.rsplit('.').next().unwrap_or(name)))
        } else {
            "?".to_owned()
        };
    }
    if first == "new" && !rest.starts_with(is_word) {
        return "?".to_owned();
    }
    if first == "new"
        && let Some(open) = text.find('{')
        && !text[..open].contains('(')
    {
        // `new Row { Name = "a" }`
        return form(&format!("{}()", text[..open].trim_end()));
    }
    if text.starts_with(|ch: char| ch.is_ascii_digit())
        && text.ends_with(['m', 'M', 'u', 'U'])
        && !text.starts_with("0x")
    {
        return known(if text.ends_with(['m', 'M']) {
            "decimal"
        } else {
            "uint"
        });
    }
    let form = form(text);
    match form.strip_prefix('=') {
        Some("Class") => known("Type"),
        Some(name) => known(csharp_type(name)),
        None if form.ends_with("GetType()") => known("Type"),
        None => form,
    }
}

/// The keywords of C# for types in the words that Java and C# share here.
pub(crate) fn csharp_type(name: &str) -> &str {
    match name {
        "string" => "String",
        "object" | "dynamic" => "Object",
        "bool" => "boolean",
        "sbyte" => "byte",
        _ => name,
    }
}

fn form(argument: &str) -> String {
    let text = argument.trim();
    let known = |name: &str| format!("={name}");
    let unknown = || "?".to_owned();
    let is_path = |text: &str| {
        !text.is_empty()
            && text
                .split('.')
                .all(|part| !part.is_empty() && part.chars().all(is_word))
    };
    match text {
        "null" => return "null".to_owned(),
        "true" | "false" => return known("boolean"),
        "" => return unknown(),
        _ => {}
    }
    if joins_string(text) {
        return known("String");
    }
    if text.starts_with(['"', '\'']) {
        let Some(end) = string(text) else {
            return unknown();
        };
        let rest = text[end..].trim_start();
        // `"a" + b` is a string whatever `b` is, `"a".length()` is not.
        return match (text.starts_with('"'), rest.chars().next()) {
            (true, None | Some('+')) => known("String"),
            (false, None) => known("char"),
            _ => unknown(),
        };
    }
    if text.starts_with(|ch: char| ch.is_ascii_digit())
        || text
            .strip_prefix('-')
            .is_some_and(|rest| rest.starts_with(|ch: char| ch.is_ascii_digit()))
    {
        let digits = text.trim_start_matches('-');
        if !digits
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '_'))
        {
            return unknown();
        }
        let hex = digits.starts_with("0x") || digits.starts_with("0X");
        return known(match digits.chars().next_back() {
            Some('l' | 'L') => "long",
            Some('f' | 'F') if !hex => "float",
            Some('d' | 'D') if !hex => "double",
            _ if !hex && digits.contains(['.', 'e', 'E']) => "double",
            _ => "int",
        });
    }
    if text.contains("->") || text.contains("::") {
        // `() -> x` and `T::run`, no call that takes them.
        let head = text.split(['-', ':']).next().unwrap_or_default();
        let plain = !head.contains('.') && !head.trim_start_matches('(').contains('(');
        if plain {
            return "->".to_owned();
        }
    }
    if let Some(name) = text.strip_suffix(".class") {
        return if is_path(name.trim_end_matches("[]")) {
            known("Class")
        } else {
            unknown()
        };
    }
    if let Some(rest) = text.strip_prefix("new ") {
        let rest = rest.trim_start();
        let end = rest
            .find(|ch: char| !(is_word(ch) || ch == '.'))
            .unwrap_or(rest.len());
        let name = rest[..end].rsplit('.').next().unwrap_or_default();
        let mut behind = rest[end..].trim_start();
        if behind.starts_with('<') {
            behind = group(behind).map_or("", |length| behind[length..].trim_start());
        }
        if behind.starts_with('[') {
            return known(&format!("{name}[]"));
        }
        // `new A(...)` alone or with a body, no call on it.
        let closed = brackets(behind).map_or("", |length| behind[length..].trim_start());
        let alone =
            closed.is_empty() || closed.starts_with('{') && brackets(closed) == Some(closed.len());
        // `new Row(1).cells()` goes on from the class.
        if behind.starts_with('(')
            && !name.is_empty()
            && let Some(steps) = closed
                .strip_prefix('.')
                .and_then(|rest| path(rest.trim_start()))
        {
            return format!("@{name}.{steps}");
        }
        return if behind.starts_with('(') && alone && !name.is_empty() {
            known(name)
        } else {
            unknown()
        };
    }
    if text.starts_with('(')
        && let Some(end) = brackets(text)
        && !text[end..].trim_start().is_empty()
    {
        // `(Type) value`; an operator behind the parenthesis makes it an expression.
        let inner = text[1..end - 1].trim();
        let plain = inner.split('<').next().unwrap_or_default().trim_end();
        let name = plain.trim_end_matches("[]");
        let value = text[end..].trim_start();
        let cast = is_path(name)
            && value.starts_with(|ch: char| is_word(ch) || matches!(ch, '(' | '"' | '\''))
            && !value.starts_with("instanceof");
        return if cast {
            known(plain.rsplit('.').next().unwrap_or(plain))
        } else {
            unknown()
        };
    }
    let Some(path) = path(text) else {
        return unknown();
    };
    if path.ends_with("toString()") || path == "String.valueOf()" || path == "String.format()" {
        return known("String");
    }
    if path.ends_with("getClass()") {
        return known("Class");
    }
    // The values of the wrappers are numbers themselves.
    let constant = path.split_once('.').filter(|(_, name)| {
        matches!(
            *name,
            "MAX_VALUE" | "MIN_VALUE" | "NaN" | "POSITIVE_INFINITY" | "NEGATIVE_INFINITY"
        )
    });
    match constant.map(|(wrapper, _)| wrapper) {
        Some("Integer") => known("int"),
        Some(wrapper @ ("Long" | "Double" | "Float" | "Short" | "Byte")) => {
            known(&wrapper.to_ascii_lowercase())
        }
        _ => format!("@{path}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csharp_arguments_tell_their_type() {
        for (call, expected) in [
            (
                "f(typeof(Row), nameof(a.B), a.GetType())",
                "=Type,=String,=Type",
            ),
            (
                "f(x => x.Go(), async (a, b) => { }, delegate { })",
                "->,->,->",
            ),
            (
                "f($\"{a}\", 1.5m, true, (string)a)",
                "=String,=decimal,=boolean,=String",
            ),
            (
                "f(new Row { Name = 1 }, new Row<A>(1), new(), new[] { 1 })",
                "=Row,=Row,?,?",
            ),
            ("f(name: 1, out var a, ref b, await c)", "?,?,?,?"),
            ("f(a as b.Row<C>, a ?? b, !a, a.b)", "=Row,?,?,@a.b"),
        ] {
            let forms = opening(call, "f")
                .and_then(|text| arguments(text, csharp_form))
                .unwrap_or_default();
            assert_eq!(forms.join(","), expected, "{call}");
        }
    }

    #[test]
    fn kotlin_arguments_tell_their_type() {
        for (call, expected) in [
            (
                "f(Row::class, a.Row::class.java, Row::class.asTypeName(), Row::name)",
                "=KClass,=Class,@KClass.asTypeName(),->",
            ),
            (
                "f(\"a $b\", name = \"x\", rows = listOf(1, 2), { it }, 5)",
                "=String,name:=String,rows:=List,->,=int",
            ),
            ("f(a as Row<B>, a ?: b, a?.c, *d, a!!)", "=Row,?,?,?,@a"),
            ("f(Row(1), a == b, x = y == z)", "@Row(),?,x:?"),
            (
                "f(classOf[Row], x => x + 1, s\"$a\", a = 1)",
                "=Class,->,=String,a:=int",
            ),
        ] {
            let forms = opening(call, "f")
                .and_then(|text| arguments(text, kotlin_form))
                .unwrap_or_default();
            assert_eq!(forms.join(","), expected, "{call}");
        }
        let call = "f(a = \"x\", B::class.c(), { d -> e }, listOf<F>(1), g as H?)";
        for end in 0..call.len() {
            let _ = opening(&call[..end], "f").and_then(|text| arguments(text, kotlin_form));
            let _ = kotlin_form(&call[end..]);
        }
    }

    #[test]
    fn arguments_tell_their_type() {
        for (call, expected) in [
            (
                "f(\"a, )\" + b, 'c', 1, 2L, 1.5, 0xFF)",
                "=String,=char,=int,=long,=double,=int",
            ),
            (
                "f(String.class, int[].class, null, true)",
                "=Class,=Class,null,=boolean",
            ),
            (
                "f(new Row(1, 2), new Map<String, Row>() { int a; }, new int[] {1, 2})",
                "=Row,=Map,=int[]",
            ),
            (
                "f(new Row(1).name(), a.b(c, d).e, x < y, a > b)",
                "@Row.name(),@a.b().e,?,?",
            ),
            ("f((Class<T>) t, (a) + b, (List<A>) null)", "=Class,?,=List"),
            (
                "f(x -> g(x), (a, b) -> a, Row::new, a.map(b -> c))",
                "->,->,->,@a.map()",
            ),
            (
                "f(name, this.row, this, \"a\".length())",
                "@name,@this.row,@this,?",
            ),
            ("f(a /* , */, // b )\n c)", "?,?"),
            (
                "f(a + \"x\", g(b).toString(), row.getClass(), Long.MIN_VALUE)",
                "=String,=String,=Class,=long",
            ),
            ("f(\"\"\"\n a, b\n \"\"\")", "=String"),
        ] {
            let forms = opening(call, "f")
                .and_then(|text| arguments(text, form))
                .unwrap_or_default();
            assert_eq!(forms.join(","), expected, "{call}");
        }
        assert_eq!(opening("a.of(x).f <T> (y)", "f"), Some("y)"));
        let call = "f(new A<B>(\"x\", '\\'') { }, (C) d, e -> { g(); })";
        for end in 0..call.len() {
            let _ = opening(&call[..end], "f").and_then(|text| arguments(text, csharp_form));
        }
    }
}
