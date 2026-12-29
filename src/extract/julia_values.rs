//! What the arguments of a Julia call tell about their types. The resolver picks the methods that
//! a call can run by them (`crate::resolve::julia`).

use crate::domain::facts::{Facts, NO_ARITY, NO_BYTE, RefKind, SourceIdentity, SourceIdentityKind};
use crate::domain::hash::{FastMap, FastSet};

/// More arguments than any method needs to be told apart.
const ARGUMENTS: usize = 8;

/// Adds one file-level identity with a line `byte<TAB>form,form` per telling call: `=Int64` for a
/// known type, `@row` for a variable, `?` for anything else. `{2}` in front counts the type
/// parameters of a call like `Table{Int, Row}(3)`; `!` alone marks a call of a local value.
pub(super) fn add(source: &str, spans: &[(usize, usize)], facts: &mut Facts) {
    add_imported_names(source, facts);
    let mut lines = String::new();
    let mut collected: FastMap<u32, FastSet<&str>> = FastMap::default();
    let mut bound: FastMap<u32, FastSet<&str>> = FastMap::default();
    for reference in &facts.refs {
        if reference.kind != RefKind::Call || reference.byte == NO_BYTE {
            continue;
        }
        let mut scope = reference.scope.filter(|_| reference.qualifier.is_none());
        let mut local = false;
        while let Some(at) = scope {
            let Some(symbol) = facts.symbols.get(at as usize) else {
                break;
            };
            if symbol.kind().is_callable() {
                local |= bound
                    .entry(at)
                    .or_insert_with(|| {
                        spans
                            .get(at as usize)
                            .and_then(|&(start, end)| source.get(start..end))
                            .map(bound_names)
                            .unwrap_or_default()
                    })
                    .contains(reference.name.as_str());
            }
            scope = symbol.parent;
        }
        if local {
            lines.push_str(&format!("{}\t!\n", reference.byte));
            continue;
        }
        let Some(rest) = source
            .get(reference.byte as usize..)
            .and_then(|rest| rest.strip_prefix(reference.name.as_str()))
        else {
            continue;
        };
        let (curly, rest) = match rest.strip_prefix('{').map(|_| group(rest)) {
            Some(Some(end)) => (split(&rest[1..end - 1]).len(), &rest[end..]),
            Some(None) => continue,
            None => (0, rest),
        };
        let mut forms = Vec::new();
        let inside = group(rest).map(|end| &rest[1..end - 1]);
        // `iterate(Lines(d), state...)`: what stands in front of the splat is known.
        if reference.arity == NO_ARITY
            && let Some(inside) = inside
        {
            forms = split(inside)
                .into_iter()
                .take_while(|argument| !argument.trim_end().ends_with("..."))
                .take(ARGUMENTS)
                .map(form)
                .collect();
            if forms.iter().all(|form| form == "?") {
                forms.clear();
            }
        } else if usize::from(reference.arity) <= ARGUMENTS
            && let Some(inside) = inside
        {
            forms = split(inside).into_iter().map(form).collect();
            // `map(xs) do x … end`
            if forms.len() + 1 == usize::from(reference.arity) {
                forms.insert(0, "=Function".to_owned());
            }
            if forms.len() != usize::from(reference.arity) || forms.iter().all(|form| form == "?") {
                forms.clear();
            }
        }
        // `Row(ps::Pair...) = Row(ps)` passes a tuple.
        if let Some(at) = reference.scope
            && forms.iter().any(|form| form.starts_with('@'))
        {
            let names = collected.entry(at).or_insert_with(|| {
                spans
                    .get(at as usize)
                    .and_then(|&(start, end)| source.get(start..end))
                    .map(collected_names)
                    .unwrap_or_default()
            });
            for form in &mut forms {
                if form
                    .strip_prefix('@')
                    .is_some_and(|name| names.contains(name))
                {
                    "=Tuple".clone_into(form);
                }
            }
        }
        if curly == 0 && forms.is_empty() {
            continue;
        }
        lines.push_str(&reference.byte.to_string());
        lines.push('\t');
        if curly > 0 {
            lines.push_str(&format!("{{{curly}}}"));
        }
        lines.push_str(&forms.join(","));
        lines.push('\n');
    }
    if lines.is_empty() {
        return;
    }
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    identities.push(SourceIdentity {
        kind: SourceIdentityKind::CallArguments,
        index: 0,
        identity: lines,
    });
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

/// `import Graphs: nv, ne` names what the module may extend.
fn add_imported_names(source: &str, facts: &mut Facts) {
    if facts.imports.is_empty() {
        return;
    }
    let lines: Vec<&str> = source.lines().collect();
    for import in &mut facts.imports {
        let from = (import.line as usize).saturating_sub(1);
        let Some(first) = lines.get(from).map(|line| line.trim_start()) else {
            continue;
        };
        if !first.starts_with("import ") && !first.starts_with("using ") {
            continue;
        }
        let mut open = true;
        for (at, line) in lines[from..].iter().enumerate() {
            let line = line.split('#').next().unwrap_or(line).trim();
            let list = match at {
                0 => line.split_once(": ").map(|(_, list)| list),
                _ => Some(line),
            };
            open = line.ends_with([',', ':']) || at > 0 && line.is_empty() && open;
            import.names.extend(
                list.unwrap_or_default()
                    .split(',')
                    .map(|name| name.split(" as ").next().unwrap_or(name).trim())
                    .filter(|name| is_name(name))
                    .map(crate::domain::name::Name::from),
            );
            if !open {
                break;
            }
        }
    }
}

/// Every name that a function binds itself: its parameters, what it assigns, loops, blocks and
/// anonymous functions name.
fn bound_names(function: &str) -> FastSet<&str> {
    let mut names = FastSet::default();
    if let Some(open) = function.find('(')
        && let Some(end) = group(&function[open..])
    {
        for part in function[open + 1..open + end - 1].split([',', ';']) {
            add_names(part.split('=').next().unwrap_or(part), &mut names);
        }
    }
    for statement in function.split(['\n', ';']) {
        let mut text = statement.trim();
        if text.starts_with('#') {
            continue;
        }
        if let Some((mark, rest)) = text.split_once(' ')
            && (mark.starts_with('@') || matches!(mark, "local" | "const"))
        {
            text = rest;
        }
        if let Some(list) = text.strip_prefix("let ") {
            for part in list.split(',') {
                add_names(part.split('=').next().unwrap_or(part), &mut names);
            }
        } else if let Some((left, right)) = text.split_once('=')
            && !right.starts_with(['=', '>'])
            && !left.contains(|ch: char| {
                !(ch.is_alphanumeric() || matches!(ch, '_' | '!' | ',' | ' ' | ':' | '{' | '}'))
            })
            && !left.ends_with('!')
        {
            add_names(left, &mut names);
        }
        if let Some(name) = text.strip_prefix("catch ") {
            add_names(name, &mut names);
        }
        for (at, word) in text.match_indices("for ") {
            let rest = &text[at + word.len()..];
            let end = [" in ", "=", "∈"]
                .iter()
                .filter_map(|mark| rest.find(mark))
                .min()
                .unwrap_or(0);
            add_names(&rest[..end], &mut names);
        }
        if let Some((_, list)) = text.split_once(" do ") {
            add_names(list, &mut names);
        }
        for (at, _) in text.match_indices("->") {
            let head = text[..at].trim_end();
            let start = if head.ends_with(')') {
                head.rfind('(')
            } else {
                head.rfind(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '!')))
                    .map(|at| at + head[at..].chars().next().map_or(1, char::len_utf8))
                    .or(Some(0))
            };
            add_names(&head[start.unwrap_or(head.len())..], &mut names);
        }
    }
    names
}

/// The parameters `xs...` that nothing else in the function may bind: each holds a tuple.
fn collected_names(function: &str) -> FastSet<&str> {
    let mut names = FastSet::default();
    let Some(open) = function.find('(') else {
        return names;
    };
    let Some(end) = group(&function[open..]).map(|end| open + end) else {
        return names;
    };
    let body = &function[end..];
    let mut binders: Option<Vec<&str>> = None;
    for part in split(&function[open + 1..end - 1]) {
        let Some(part) = part.trim().strip_suffix("...") else {
            continue;
        };
        let name = part.split("::").next().unwrap_or(part).trim();
        if !is_name(name) {
            continue;
        }
        let binders = binders.get_or_insert_with(|| {
            let mut binders = Vec::new();
            for statement in statements(body) {
                add_binders(statement, &mut binders);
            }
            binders
        });
        let bound = binders
            .iter()
            .any(|binder| words_of(binder, name).next().is_some())
            || words_of(body, name).any(|at| is_assigned(&body[at + name.len()..]));
        if !bound {
            names.insert(name);
        }
    }
    names
}

/// Where the whole word `name` stands in a text.
fn words_of<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    let is_word = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '!');
    text.match_indices(name)
        .map(|(at, _)| at)
        .filter(move |&at| {
            !text[..at].ends_with(is_word) && !text[at + name.len()..].starts_with(is_word)
        })
}

/// Whether ` = 1`, ` += 1` or `::Int = 3` follows a name.
fn is_assigned(behind: &str) -> bool {
    let behind = behind.trim_start_matches([' ', '\t']);
    if behind.starts_with("::") {
        return true;
    }
    let bytes = behind.as_bytes();
    let at = usize::from(matches!(
        bytes.first(),
        Some(b'+' | b'-' | b'*' | b'/' | b'|' | b'&' | b'^' | b'%')
    ));
    bytes.get(at) == Some(&b'=') && !matches!(bytes.get(at + 1), Some(b'=' | b'>'))
}

/// The statements of a function; one goes on over the lines of an open bracket and behind a comma.
fn statements(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut found = Vec::new();
    let (mut from, mut at, mut depth) = (0, 0, 0usize);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' | b'\'' => {
                // An open text ends with the function.
                at = quoted(bytes, at).unwrap_or(bytes.len());
                continue;
            }
            b'#' => {
                at += body[at..].find('\n').unwrap_or(bytes.len() - at);
                continue;
            }
            b';' | b'\n'
                if depth == 0 && !(byte == b'\n' && body[from..at].trim_end().ends_with(',')) =>
            {
                found.push(&body[from..at]);
                from = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    found.push(&body[from..]);
    found
}

/// The parts of a statement in which a name may be bound: `x, y` of `x, y = 1, 2`, what stands
/// between `for` and `in`, behind `do` and in front of `->`, and whole declarations. A part may
/// hold more than names; what is only read there counts as bound.
fn add_binders<'a>(statement: &'a str, binders: &mut Vec<&'a str>) {
    let text = statement.trim();
    let word = |word: &str| {
        text.strip_prefix(word)
            .is_some_and(|rest| rest.starts_with([' ', '\t', '\n']))
    };
    let declares = [
        "let", "local", "global", "const", "catch", "function", "macro",
    ];
    if declares.into_iter().any(word)
        || text.starts_with('@')
            && ["function ", "local ", "let "]
                .into_iter()
                .any(|word| text.contains(word))
    {
        binders.push(text);
        return;
    }
    let mut depth = 0usize;
    for (at, ch) in text.char_indices() {
        match ch {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            '=' if depth == 0
                && !text[at + 1..].starts_with(['=', '>'])
                && !text[..at].ends_with(['=', '<', '>', '!']) =>
            {
                binders.push(&text[..at]);
            }
            _ => {}
        }
    }
    for at in words_of(text, "for") {
        let rest = &text[at + "for".len()..];
        binders.push(loop_names(rest).unwrap_or(rest));
        // `for x in rows, xs in x`
        let mut commas = rest.match_indices(',');
        for (comma, _) in commas.by_ref().take(ARGUMENTS) {
            binders.extend(loop_names(&rest[comma + 1..]));
        }
        if commas.next().is_some() {
            binders.push(rest);
        }
    }
    for at in words_of(text, "do") {
        let rest = &text[at + "do".len()..];
        binders.push(rest.split('\n').next().unwrap_or(rest));
    }
    for (at, _) in text.match_indices("->") {
        let head = text[..at].trim_end();
        let start = if head.ends_with(')') {
            opening(head)
        } else {
            head.rfind(['(', ',', '=', ' ', '\n'])
        };
        binders.push(&head[start.unwrap_or(0)..]);
    }
}

/// What stands in front of `in`, `=` or `∈` of a loop.
fn loop_names(text: &str) -> Option<&str> {
    let end = [" in ", "=", "∈"]
        .iter()
        .filter_map(|mark| text.find(mark))
        .min()?;
    Some(&text[..end])
}

/// The bracket that the last one of a text closes.
fn opening(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, ch) in text.char_indices().rev() {
        match ch {
            ')' | '}' | ']' => depth += 1,
            '(' | '{' | '[' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The names of `(a, b::Int, c...)`.
fn add_names<'a>(list: &'a str, names: &mut FastSet<&'a str>) {
    for part in list.split(',') {
        let name = part.split("::").next().unwrap_or(part);
        let name = name.trim_matches(|ch: char| matches!(ch, '(' | ')' | '.' | ' ' | '\t'));
        if is_name(name) {
            names.insert(name);
        }
    }
}

/// The end of the bracket group that `text` starts with, behind strings and characters.
fn group(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = 0;
    let bytes = text.as_bytes();
    if !matches!(bytes.first(), Some(b'(' | b'{' | b'[')) {
        return None;
    }
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            b'"' | b'\'' => {
                at = quoted(bytes, at)?;
                continue;
            }
            b'#' => return None,
            _ => {}
        }
        at += 1;
    }
    None
}

/// The place behind the string or character that starts at `at`; a transposing `x'` is one byte.
fn quoted(bytes: &[u8], at: usize) -> Option<usize> {
    let quote = bytes[at];
    let before = at.checked_sub(1).map(|before| bytes[before]);
    if quote == b'\''
        && before.is_some_and(|before| {
            before.is_ascii_alphanumeric() || matches!(before, b'_' | b')' | b']' | b'}' | b'\'')
        })
    {
        return Some(at + 1);
    }
    let long = bytes[at..].starts_with(b"\"\"\"");
    let mark: &[u8] = if long { b"\"\"\"" } else { &bytes[at..=at] };
    let mut end = at + mark.len();
    while end < bytes.len() {
        if bytes[end] == b'\\' {
            end += 2;
        } else if bytes[end..].starts_with(mark) {
            return Some(end + mark.len());
        } else {
            end += 1;
        }
    }
    None
}

/// The positional arguments between the brackets of a call.
fn split(inside: &str) -> Vec<&str> {
    let bytes = inside.as_bytes();
    let mut parts = Vec::new();
    let (mut from, mut at) = (0, 0);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'{' | b'[' => match group(&inside[at..]) {
                Some(end) => at += end,
                None => return Vec::new(),
            },
            b'"' | b'\'' => match quoted(bytes, at) {
                Some(end) => at = end,
                None => return Vec::new(),
            },
            b',' => {
                parts.push(&inside[from..at]);
                at += 1;
                from = at;
            }
            // Names follow: `f(x; by = first)`.
            b';' => break,
            // The rest belongs to the generator: `f(x for x in rows, y in x)`.
            b'f' if starts_generator(bytes, at) => at = inside.len(),
            _ => at += 1,
        }
    }
    parts.push(&inside[from..at]);
    parts.retain(|part| !part.trim().is_empty() && !is_named(part));
    parts
}

/// Whether the word `for` stands at a place behind the value of a generator.
fn starts_generator(bytes: &[u8], at: usize) -> bool {
    let blank = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_whitespace);
    let before = at.checked_sub(1).and_then(|before| bytes.get(before));
    bytes[at..].starts_with(b"for")
        && blank(bytes.get(at + 3))
        && (blank(before) || matches!(before, Some(b')' | b']' | b'}' | b'"' | b'\'')))
}

/// `row for row in rows`, outside of brackets and texts.
fn is_generator(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let end = match byte {
            b'(' | b'{' | b'[' => group(&text[at..]).map(|end| at + end),
            b'"' | b'\'' => quoted(bytes, at),
            b'f' if starts_generator(bytes, at) => return true,
            _ => Some(at + 1),
        };
        match end {
            Some(end) => at = end,
            None => return false,
        }
    }
    false
}

/// `by = first`, no `==` and no `=>`.
fn is_named(argument: &str) -> bool {
    argument
        .trim_start()
        .split_once('=')
        .is_some_and(|(name, value)| is_name(name.trim_end()) && !value.starts_with(['=', '>']))
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(|ch: char| ch.is_ascii_digit())
        && text
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '!'))
}

/// The form of one argument.
fn form(argument: &str) -> String {
    let mut argument = argument.trim();
    // `(row)` is `row`, `(a, b)` and `()` are tuples; no source nests brackets deeper for nothing.
    for _ in 0..8 {
        if is_generator(argument) {
            return "=Generator".to_owned();
        }
        if !argument.starts_with('(') || group(argument) != Some(argument.len()) {
            break;
        }
        let inside = argument[1..argument.len() - 1].trim();
        if is_generator(inside) {
            return "=Generator".to_owned();
        }
        if inside.contains(';') {
            return "?".to_owned();
        }
        let parts = split(inside);
        if inside.is_empty() || parts.len() > 1 || parts.len() == 1 && inside.ends_with(',') {
            return "=Tuple".to_owned();
        }
        let [only] = parts.as_slice() else {
            return "?".to_owned();
        };
        argument = only.trim();
    }
    let bytes = argument.as_bytes();
    let whole = |end: Option<usize>| end == Some(argument.len());
    let known = match bytes.first() {
        Some(b'"') if whole(quoted(bytes, 0)) => "String",
        Some(b'\'') if whole(quoted(bytes, 0)) => "Char",
        Some(b':') if is_name(&argument[1..]) => "Symbol",
        _ if matches!(argument, "true" | "false") => "Bool",
        _ if argument == "nothing" => "Nothing",
        _ if is_number(argument.strip_prefix('-').unwrap_or(argument)) => {
            if argument.contains('.') {
                "Float64"
            } else {
                "Int64"
            }
        }
        _ if is_name(argument) => return format!("@{argument}"),
        _ => match operator(argument) {
            Some("->") => "Function",
            Some("=>") => "Pair",
            Some(":") => "UnitRange",
            Some(_) => return "?".to_owned(),
            None => return made(argument),
        },
    };
    format!("={known}")
}

fn is_number(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_ascii_digit())
        && text
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '_'))
        && !text.contains("..")
}

/// The operator that decides the type of `a => b`, `x -> y` or `1:n`; any other one hides it.
fn operator(argument: &str) -> Option<&str> {
    let bytes = argument.as_bytes();
    let (mut at, mut found) = (0, None);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'{' | b'[' => match group(&argument[at..]) {
                Some(end) => at += end,
                None => return Some("?"),
            },
            b'"' | b'\'' => match quoted(bytes, at) {
                Some(end) => at = end,
                None => return Some("?"),
            },
            b'-' if bytes.get(at + 1) == Some(&b'>') => return Some("->"),
            b'=' if bytes.get(at + 1) == Some(&b'>') => return Some("=>"),
            b':' if bytes.get(at + 1) != Some(&b':') && at > 0 && bytes[at - 1] != b':' => {
                found = found.or(Some(":"));
                at += 1;
            }
            _ if byte.is_ascii_alphanumeric()
                || !byte.is_ascii()
                || matches!(byte, b'_' | b'.' | b'!') =>
            {
                at += 1;
            }
            _ => {
                found = Some("?");
                at += 1;
            }
        }
    }
    found
}

/// `Stack(…)`, `Stack{Int}(…)`: a call of a type makes one of it; `[…]` is a vector.
fn made(argument: &str) -> String {
    let end = argument
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .unwrap_or(argument.len());
    let (name, mut rest) = argument.split_at(end);
    if name.is_empty() {
        let list = rest.starts_with('[')
            && group(rest) == Some(rest.len())
            && !rest.contains([';', '\n'])
            && !rest.contains(" for ")
            && rest.contains(',');
        return if list { "=Vector" } else { "?" }.to_owned();
    }
    if rest.starts_with('{') {
        let Some(end) = group(rest) else {
            return "?".to_owned();
        };
        rest = &rest[end..];
    }
    if name.starts_with(char::is_uppercase)
        && rest.starts_with('(')
        && group(rest) == Some(rest.len())
    {
        format!("={name}")
    } else {
        "?".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_and_changed_sources_end() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        let source = "function run(a, (b, c)::T{K}; d = 'x', e = \"\"\"s\"\"\") # ü\n  f{Int}(x' * y, \"a\\\"b\", 'ß', [1, 2]) do z\n    z -> z => 1:n\n  end\nend";
        for (at, _) in source.char_indices() {
            for changed in [
                source[..at].to_owned(),
                source[at..].to_owned(),
                format!("{}({}", &source[..at], &source[at..]),
                format!("{}'{}", &source[..at], &source[at..]),
            ] {
                assert!(bound_names(&changed).iter().all(|name| is_name(name)));
                assert!(collected_names(&changed).iter().all(|name| is_name(name)));
                for argument in split(&changed) {
                    assert!(!form(argument).is_empty(), "{changed}");
                }
            }
        }
        proof.keep();
    }

    #[test]
    fn a_name_that_is_bound_again_holds_no_tuple() {
        for (body, holds) in [
            ("w(xs)", true),
            ("n = length(xs)", true),
            ("for x in xs\n    w(x)\nend", true),
            ("if xs == other\n    w(xs)\nend", true),
            ("w(xs) do x\n    x\nend", true),
            ("# don't\n    w(xs, \"xs = 1\")", false),
            ("foreach(rows) do xs\n    w(xs)\nend", false),
            ("foreach(rows) do (xs, y)\n    w(xs)\nend", false),
            ("xs, n = prepare(xs)\n    w(xs)", false),
            ("xs,\n    n = prepare(xs)", false),
            ("for (i, xs) in enumerate(rows)\n    w(xs)\nend", false),
            ("for y in rows, xs in y\n    w(xs)\nend", false),
            ("map((xs, i) -> w(xs), rows)", false),
            ("map(((xs, i), j) -> w(xs), rows)", false),
            ("map(xs -> w(xs), rows)", false),
            ("[w(xs) for (xs, y) in rows]", false),
            ("xs::Int = 3\n    w(xs)", false),
            ("xs += 1", false),
            ("local xs\n    w(xs)", false),
            ("function g(a, xs)\n    w(xs)\nend", false),
            ("g(xs) = w(xs)", false),
        ] {
            let function = format!("function f(a, xs...)\n    {body}\nend");
            assert_eq!(collected_names(&function).contains("xs"), holds, "{body}");
        }
    }

    #[test]
    fn arguments_tell_their_type() {
        for (argument, expected) in [
            ("3", "=Int64"),
            ("-1.5", "=Float64"),
            ("\"a, b\"", "=String"),
            ("'c'", "=Char"),
            (":key", "=Symbol"),
            ("row", "@row"),
            ("\"a\" => 2", "=Pair"),
            ("x -> x + 1", "=Function"),
            ("1:n", "=UnitRange"),
            ("Stack{Int}(3)", "=Stack"),
            ("Stack(3).size", "?"),
            ("x'", "?"),
            ("[1, 2]", "=Vector"),
            ("[x for x in y, z in w]", "?"),
            ("x for x in 1:2", "=Generator"),
            ("k => v for (k, v) in rows", "=Generator"),
            ("((x, 1) for x in y, z in w)", "=Generator"),
            ("(load(x for x in y))", "?"),
            ("\"a for b\"", "=String"),
            ("a + b", "?"),
            ("load(x)", "?"),
            ("a ? b : c", "?"),
        ] {
            assert_eq!(form(argument), expected, "{argument}");
        }
        let names = bound_names(
            "function run(a, b::Int = 1; key = 2)\n    c, d = load()\n    @inbounds e = 1\n    for (i, x) in d\n        f(y -> y, (z, w) -> z; g = 3)\n    end\n    c == h\nend",
        );
        for (name, expected) in [
            ("a", true),
            ("b", true),
            ("key", true),
            ("c", true),
            ("d", true),
            ("e", true),
            ("i", true),
            ("x", true),
            ("y", true),
            ("w", true),
            ("f", false),
            ("h", false),
            ("load", false),
        ] {
            assert_eq!(names.contains(name), expected, "{name}");
        }
        assert_eq!(split("a, by = first, (b, c); rev = true"), ["a", " (b, c)"]);
        assert_eq!(split("a == b, \"x,y\""), ["a == b", " \"x,y\""]);
        assert_eq!(
            split("a, x for x in y, z in w"),
            ["a", " x for x in y, z in w"]
        );
    }
}
