//! What the arguments of a Julia call tell about their types. The resolver picks the methods that
//! a call can run by them (`crate::resolve::julia`).

use super::constant_reads::{Scopes, line_symbol};
use super::engine::Spans;
use crate::domain::facts::{
    Facts, NO_ARITY, NO_BYTE, RefKind, SourceIdentity, SourceIdentityKind, SymKind,
};
use crate::domain::hash::{FastMap, FastSet};

/// More arguments than any method needs to be told apart.
const ARGUMENTS: usize = 8;

/// Adds one file-level identity with a line `byte<TAB>form,form` per telling call: `=Int64` for a
/// known type, `@row` for a variable, `?` for anything else. `{2}` in front counts the type
/// `import ..Shop as SH` calls the module `SH`, which the readers leave out.
fn import_aliases(source: &str, facts: &mut Facts) {
    if !source.contains(" as ") {
        return;
    }
    for (at, line) in source.lines().enumerate() {
        let Some(list) = line.trim_start().strip_prefix("import ") else {
            continue;
        };
        let list = list.split('#').next().unwrap_or(list);
        // `import Shop: sell as sold` renames a function.
        if list.contains(": ") {
            continue;
        }
        let line = at as u32 + 1;
        for (module, alias) in list.split(',').filter_map(|part| part.split_once(" as ")) {
            let (module, alias) = (module.trim(), alias.trim());
            if !is_name(alias) || !is_name(module.rsplit('.').next().unwrap_or(module)) {
                continue;
            }
            let mut known = facts.imports.iter_mut();
            match known.find(|import| import.line == line && import.spec.as_str() == module) {
                Some(import) => import.alias = Some(alias.into()),
                None => facts.imports.push(crate::domain::facts::Import {
                    spec: module.into(),
                    alias: Some(alias.into()),
                    line,
                    ..crate::domain::facts::Import::default()
                }),
            }
        }
    }
    super::engine::sort_imports(&mut facts.imports);
}

/// parameters of a call like `Table{Int, Row}(3)`; `!` alone marks a call of a local value.
pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    import_aliases(source, facts);
    add_imported_names(source, facts);
    let deprecated = add_deprecated(source, spans, facts);
    let blocks = test_blocks(source);
    let mut lines = String::new();
    // What a function or a block of a test says about its own names, by its first byte.
    let mut own_names: FastMap<usize, FastMap<&str, String>> = FastMap::default();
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
        if local || deprecated.contains(&reference.byte) {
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
        let end = group(rest);
        let inside = end.map(|end| &rest[1..end - 1]);
        // `map(xs) do x … end`
        let block = end.is_some_and(|end| {
            let behind = rest[end..].trim_start_matches([' ', '\t']);
            word_at(behind, 0) == Some("do")
        });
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
            if block {
                forms.insert(0, "=Function".to_owned());
            }
            if forms.len() != usize::from(reference.arity) || forms.iter().all(|form| form == "?") {
                forms.clear();
            }
        }
        // `Row(ps::Pair...) = Row(ps)` passes a tuple, `row = Row(1)` makes `row` a `Row`.
        let function = reference
            .scope
            .filter(|&at| facts.symbols[at as usize].kind().is_callable())
            .and_then(|at| spans.get(at as usize).copied());
        let part = function.or_else(|| {
            let byte = reference.byte as usize;
            let behind = blocks.partition_point(|&(start, _)| start <= byte);
            let block = blocks.get(behind.checked_sub(1)?)?;
            (byte < block.1).then_some(*block)
        });
        if let Some((start, end)) = part
            && forms.iter().any(|form| form.starts_with('@'))
        {
            let names = own_names.entry(start).or_insert_with(|| {
                source
                    .get(start..end)
                    .map(|text| known_names(text, function.is_some()))
                    .unwrap_or_default()
            });
            for form in &mut forms {
                if let Some(known) = form.strip_prefix('@').and_then(|name| names.get(name)) {
                    known.clone_into(form);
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

/// `@deprecate load(r, n) fetch(r, n)` defines `load`, which runs `fetch`. Gives the bytes of the
/// defined names, which read like calls.
fn add_deprecated(source: &str, spans: &Spans, facts: &mut Facts) -> FastSet<u32> {
    let mut defined = FastSet::default();
    if !source.contains("@deprecate ") {
        return defined;
    }
    let scopes = Scopes::new(spans);
    let mut owners: FastMap<u32, u32> = FastMap::default();
    let mut end = 0;
    for (line, text) in (1_u32..).zip(source.split_inclusive('\n')) {
        end += text.len();
        let head = text.trim_start();
        let Some(rest) = head
            .strip_prefix("Base.")
            .unwrap_or(head)
            .strip_prefix("@deprecate ")
        else {
            continue;
        };
        let rest = rest.trim_start();
        let start = end - rest.len();
        let length = rest
            .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '!')))
            .unwrap_or(rest.len());
        let (name, behind) = rest.split_at(length);
        let around = scopes.at(start);
        let (Ok(byte), true) = (
            u32::try_from(start),
            is_name(name)
                && group(behind).is_some()
                && around.is_none_or(|at| facts.symbols[at as usize].kind() == SymKind::Mod),
        ) else {
            continue;
        };
        let mut symbol = line_symbol(source, SymKind::Fn, name, start, line, '#');
        symbol.parent = around;
        symbol.exported = true;
        if let Ok(own) = u32::try_from(facts.symbols.len()) {
            owners.insert(line, own);
        }
        facts.symbols.push(symbol);
        defined.insert(byte);
    }
    for reference in &mut facts.refs {
        if let Some(&own) = owners.get(&reference.line)
            && reference.byte != NO_BYTE
        {
            reference.scope = Some(own);
        }
    }
    defined
}

/// The blocks `@testset "rows" begin .. end` at the start of a line: each has names of its own.
fn test_blocks(source: &str) -> Vec<(usize, usize)> {
    let mut blocks = Vec::new();
    let (mut from, mut open) = (0, None);
    for line in source.split_inclusive('\n') {
        let text = line.trim_end();
        if text.starts_with("@testset") && text.ends_with(" begin") {
            open = open.or(Some(from));
        } else if text == "end"
            && let Some(start) = open.take()
        {
            blocks.push((start, from));
        }
        from += line.len();
    }
    blocks
}

/// The names that a function or block binds itself, with the form of what they hold: `=Row` where
/// each assignment makes a `Row`, `=Tuple` for a parameter `xs...`, `?` where it is open.
fn known_names(text: &str, function: bool) -> FastMap<&str, String> {
    let mut names: FastMap<&str, String> = FastMap::default();
    let unknown = || "?".to_owned();
    let mut body = text;
    let mut header = "";
    if function {
        let Some(open) = text.find('(') else {
            return names;
        };
        let Some(end) = group(&text[open..]).map(|end| open + end) else {
            return names;
        };
        header = &text[open + 1..end - 1];
        body = &text[end..];
    }
    for statement in statements(body) {
        let statement = statement.trim();
        let mut rest = statement;
        if let Some((name, value)) = statement.split_once('=')
            && let name = name.trim_end()
            && is_name(name)
            && !value.starts_with(['=', '>'])
        {
            let made = Some(form(value)).filter(|form| form.starts_with('='));
            let made = made.unwrap_or_else(unknown);
            names
                .entry(name)
                .and_modify(|known| {
                    if *known != made {
                        *known = unknown();
                    }
                })
                .or_insert_with(|| made.clone());
            rest = value;
        }
        add_binders(rest, &mut |part| {
            for name in words(part) {
                names.insert(name, unknown());
            }
        });
    }
    // A parameter has another value first.
    for name in words(header) {
        if let Some(form) = names.get_mut(name) {
            *form = unknown();
        }
    }
    for part in split(header) {
        if let Some(part) = part.trim().strip_suffix("...") {
            let name = part.split("::").next().unwrap_or(part).trim();
            if is_name(name) {
                names.entry(name).or_insert_with(|| "=Tuple".to_owned());
            }
        }
    }
    names
}

/// The names in a text, without those in front of `[` and `.` and what stands between `[` and `]`:
/// `rows[at] = 1` and `row.size = 1` bind nothing.
fn words(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let is_word = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '!');
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(ch) = text[at..].chars().next() {
        if is_word(ch) {
            let end = text[at..]
                .find(|ch: char| !is_word(ch))
                .map_or(text.len(), |end| at + end);
            let member = at > 0 && bytes[at - 1] == b'.' && !text[..at].ends_with("..");
            // `xs...` is a name as well.
            let owner =
                matches!(bytes.get(end), Some(b'[' | b'.')) && !text[end..].starts_with("...");
            if !member && !owner {
                found.push(&text[at..end]);
            }
            at = end;
        } else if ch == '[' {
            at += group(&text[at..]).unwrap_or(1);
        } else {
            at += ch.len_utf8();
        }
    }
    found
}

/// The statements of a function without comments; one goes on over the lines of an open bracket
/// and behind a comma.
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
            b'#' | b'\n' | b';' => {
                let ends =
                    depth == 0 && (byte == b';' || !body[from..at].trim_end().ends_with(','));
                if ends {
                    found.push(&body[from..at]);
                }
                if byte == b'#' {
                    at += body[at..].find('\n').unwrap_or(bytes.len() - at);
                } else {
                    at += 1;
                }
                if ends {
                    from = at;
                }
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    found.push(&body[from..]);
    found
}

/// Gives `bind` the parts of a statement in which a name may be bound: `x, y` of `x, y = 1, 2`,
/// what stands between `for` and `in`, behind `do`, `let` and `catch`, in front of `->`, and the
/// parameters of a function. A part may hold more than names; what is only read there counts as
/// bound.
fn add_binders<'a>(text: &'a str, bind: &mut impl FnMut(&'a str)) {
    let bytes = text.as_bytes();
    let (mut from, mut at, mut depth) = (0, 0, 0usize);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' | b'\'' => {
                at = quoted(bytes, at).unwrap_or(bytes.len());
                continue;
            }
            b'#' => {
                at += text[at..].find('\n').unwrap_or(bytes.len() - at);
                continue;
            }
            b'-' if bytes.get(at + 1) == Some(&b'>') => {
                let head = text[..at].trim_end();
                let start = if head.ends_with(')') {
                    opening(head)
                } else {
                    head.rfind(['(', ',', '=', ' ', '\n'])
                };
                bind(&head[start.unwrap_or(0)..]);
                at += 2;
                continue;
            }
            b'=' if !matches!(bytes.get(at + 1), Some(b'=' | b'>'))
                && !text[..at].ends_with(['=', '<', '>', '!']) =>
            {
                // `(row = load())`, `f(x; row = 1)`: the word in front.
                let start = if depth == 0 {
                    from
                } else {
                    let head = text[..at].trim_end();
                    head.rfind(['(', ',', ';', ' ', '\n'])
                        .map_or(0, |at| at + 1)
                };
                bind(text[start.min(at)..at].trim());
                if depth == 0 {
                    from = at + 1;
                }
            }
            _ => {
                let Some(word) = word_at(text, at) else {
                    at += 1;
                    continue;
                };
                let behind = at + word.len();
                let line = || {
                    text[behind..]
                        .find(['\n', ';'])
                        .map_or(text.len(), |end| behind + end)
                };
                at = match word {
                    "for" => {
                        add_loop(&text[behind..], bind);
                        behind
                    }
                    "do" | "let" | "catch" | "local" | "global" | "const" => {
                        let end = line();
                        bind(&text[behind..end]);
                        end
                    }
                    "function" | "macro" => {
                        let open = behind + text[behind..].find('(').unwrap_or(text.len() - behind);
                        let end = group(&text[open..]).map_or_else(line, |end| open + end);
                        bind(&text[behind..end]);
                        end
                    }
                    _ => behind,
                };
                continue;
            }
        }
        at += 1;
    }
}

/// The names of a loop, `i, x` and `y` of `(i, x) in rows, y in x`, up to the end of its head: the
/// bracket that closes a generator, or the line.
fn add_loop<'a>(text: &'a str, bind: &mut impl FnMut(&'a str)) {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let (mut from, mut at, mut depth) = (0, 0, 0usize);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' if depth == 0 => break,
            b')' | b'}' | b']' => depth -= 1,
            b'"' | b'\'' => {
                at = quoted(bytes, at).unwrap_or(bytes.len());
                continue;
            }
            b',' if depth == 0 => {
                parts.push(&text[from..at]);
                from = at + 1;
            }
            b';' | b'\n' | b'#' if depth == 0 && !text[from..at].trim().is_empty() => break,
            _ => {}
        }
        at += 1;
    }
    parts.push(&text[from..at]);
    for (index, part) in parts.into_iter().enumerate() {
        let end = [" in ", "=", "∈"]
            .iter()
            .filter_map(|mark| part.find(mark))
            .min();
        match end {
            Some(end) => bind(&part[..end]),
            None if index == 0 => bind(part),
            None => {}
        }
    }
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

/// The word that starts at a place, no part of a name, of `:end`, `row.end` or `@let`.
fn word_at(text: &str, at: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let is_word =
        |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'!') || !byte.is_ascii();
    let before = at.checked_sub(1).and_then(|before| bytes.get(before));
    if !bytes.get(at)?.is_ascii_alphabetic()
        || before.is_some_and(|before| is_word(before) || matches!(before, b'.' | b':' | b'@'))
    {
        return None;
    }
    let length = bytes[at..].iter().take_while(|byte| is_word(byte)).count();
    text.get(at..at + length)
}

/// How a word changes the number of open blocks, `begin .. end`.
fn blocks_behind(word: &str, blocks: usize) -> usize {
    match word {
        "begin" | "let" | "if" | "try" | "while" | "for" | "function" | "do" | "quote"
        | "macro" | "struct" | "module" => blocks + 1,
        "end" => blocks.saturating_sub(1),
        _ => blocks,
    }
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
    let (mut from, mut at, mut blocks) = (0, 0, 0);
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
            b',' if blocks == 0 => {
                parts.push(&inside[from..at]);
                at += 1;
                from = at;
            }
            // Names follow: `f(x; by = first)`.
            b';' if blocks == 0 => break,
            _ => match word_at(inside, at) {
                // The rest belongs to the generator: `f(x for x in rows, y in x)`.
                Some("for") if blocks == 0 && !inside[from..at].trim().is_empty() => {
                    at = inside.len();
                }
                Some(word) => {
                    blocks = blocks_behind(word, blocks);
                    at += word.len();
                }
                None => at += 1,
            },
        }
    }
    parts.push(&inside[from..at]);
    parts.retain(|part| !part.trim().is_empty() && !is_named(part));
    parts
}

/// `row for row in rows`, outside of brackets, texts and blocks.
fn is_generator(text: &str) -> bool {
    let text = text.trim_start();
    let bytes = text.as_bytes();
    let (mut at, mut blocks) = (0, 0);
    while let Some(&byte) = bytes.get(at) {
        let end = match byte {
            b'(' | b'{' | b'[' => group(&text[at..]).map(|end| at + end),
            b'"' | b'\'' => quoted(bytes, at),
            _ => match word_at(text, at) {
                Some("for") if blocks == 0 && at > 0 => return true,
                Some(word) => {
                    blocks = blocks_behind(word, blocks);
                    Some(at + word.len())
                }
                None => Some(at + 1),
            },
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
        // `typeof(row)` is a type, `function (x) .. end` a function without a name.
        _ if argument.starts_with("typeof(") && whole(group(&argument[6..]).map(|end| end + 6)) => {
            "Type"
        }
        _ if word_at(argument, 0) == Some("function") => "Function",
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
            // `if .. end`: what stands inside says nothing about the value.
            _ if word_at(argument, at).is_some_and(|word| blocks_behind(word, 0) > 0) => {
                return Some("?");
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
                for (name, form) in known_names(&changed, at % 2 == 0) {
                    assert!(!name.is_empty() && !form.is_empty(), "{changed}");
                }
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
            ("# don't\n    w(xs, \"xs = 1\")", true),
            ("rows[xs] = 1\n    xs[1] = 2\n    row.xs = 3", true),
            ("map(function (x) w(x) end, xs)", true),
            ("map(function (xs) w(xs) end, rows)", false),
            ("map(function (a,\n    xs) w(xs) end, rows)", false),
            ("y = [x for x in rows]; z = [xs for xs in rows]", false),
            ("w((xs = 3))", false),
            ("try\n    w()\ncatch xs\n    w(xs)\nend", false),
            ("xs = Row(1)", false),
            ("a, xs... = rows", false),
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
            let names = known_names(&function, true);
            let tuple = names.get("xs").is_some_and(|form| form == "=Tuple");
            assert_eq!(tuple, holds, "{body}");
        }
    }

    #[test]
    fn a_name_holds_what_every_assignment_makes() {
        for (body, expected) in [
            ("m = Row(1)\n    w(m)", Some("=Row")),
            (
                "m = Row{Int}(1) # why\n    m = Row(2)\n    m[1] = 3",
                Some("=Row"),
            ),
            ("m = Row(1)\n    m = Other(1)", Some("?")),
            ("m = Row(1)\n    m = load()", Some("?")),
            ("m = Row(1)\n    m, n = load()", Some("?")),
            ("m = Row(1)\n    for m in rows w(m) end", Some("?")),
            ("a = Row(1)", None),
            ("w(m)", None),
        ] {
            let function = format!("function f(a)\n    {body}\nend");
            let names = known_names(&function, true);
            assert_eq!(names.get("m").map(String::as_str), expected, "{body}");
            assert_ne!(names.get("a").map(String::as_str), Some("=Row"), "{body}");
        }
    }

    #[test]
    fn blocks_keep_the_arguments_behind_them() {
        for (inside, count) in [
            ("rows, x -> begin for r in rows go(r) end end, 1", 3),
            ("begin for r in rows go(r) end; rows end, 1", 2),
            ("let a = 1, b = 2\n for x in a end end, 1", 2),
            ("if true for r in rows go(r) end end, 1", 2),
            ("try for r in rows go(r) end catch e end, 1", 2),
            ("while true for r in rows go(r) end end, 1", 2),
            ("function (x) for r in x go(r) end end, 1", 2),
            ("map(rows) do x for y in x go(y) end end, 1", 2),
            ("rows[end], :end, row.end, 1", 4),
            ("x for x in rows, y in x", 1),
            ("1, begin a end for a in rows, b in a", 2),
        ] {
            assert_eq!(split(inside).len(), count, "{inside}");
        }
        for (argument, expected) in [
            ("function (x) x end", "=Function"),
            ("typeof(row)", "=Type"),
            ("typeof(row).name", "?"),
            ("begin a => b end", "?"),
            ("if a 1:2 else 3 end", "?"),
            ("begin for x in y end end", "?"),
        ] {
            assert_eq!(form(argument), expected, "{argument}");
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
