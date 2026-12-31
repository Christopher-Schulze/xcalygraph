//! Fields and local names of Java and C# whose type has arguments: `Map<String, Row> rows`, and of
//! C# also `Row[] rows` and `int? count`. Fields and bindings keep the head of a type alone; what
//! `rows.get(..)` gives stands in the arguments.

use super::call_arguments::Texts;
use super::constant_reads::Scopes;
use super::engine::Spans;
use crate::domain::facts::{self, Binding, Facts, SourceIdentity, SourceIdentityKind};
use crate::domain::hash::FastMap;
use crate::domain::type_text;

/// Characters of a type that are read.
const LONGEST: usize = 240;

/// Adds the fields with a line `class<TAB>name<TAB>type` each and the local names with a line
/// `byte<TAB>name<TAB>type`.
pub(super) fn add(source: &str, texts: &Texts, spans: &Spans, csharp: bool, facts: &mut Facts) {
    let bytes = source.as_bytes();
    let scopes = Scopes::new(spans);
    let mut named: FastMap<&str, Vec<usize>> = FastMap::default();
    for (index, binding) in facts.bindings.iter().enumerate() {
        if binding.declared && !binding.name.is_empty() {
            named.entry(binding.name.as_str()).or_default().push(index);
        }
    }
    let (mut fields, mut locals) = (String::new(), String::new());
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    // The end of `Row` in `Row[] rows` and `Row? row`.
    let plain = |at: usize| match (bytes[at], at.checked_sub(1).map(|at| bytes[at])) {
        (b'>', _) => true,
        (b'?', Some(before)) => csharp && word_byte(before),
        (b']', Some(b'[')) => csharp && at > 1 && word_byte(bytes[at - 2]),
        _ => false,
    };
    for end in memchr::memchr3_iter(b'>', b']', b'?', bytes).filter(|&at| plain(at)) {
        // `Map<A, B> rows`, `List<Row>[] rows`, `List<Row>? rows`
        let mut at = end + 1;
        while matches!(bytes.get(at), Some(b'[' | b']' | b'?')) {
            at += 1;
        }
        let behind = at;
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let word = |at: usize| {
            bytes
                .get(at)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80)
        };
        let start = at;
        while word(at) {
            at += 1;
        }
        if at == start || start == behind {
            continue;
        }
        let name = &source[start..at];
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let ends = matches!(bytes.get(at), Some(b';' | b'=' | b',' | b')' | b'{' | b':'))
            || source[at..].starts_with("in ");
        if !ends || texts.around(end).is_some() {
            continue;
        }
        let mut from = behind.saturating_sub(LONGEST);
        while !source.is_char_boundary(from) {
            from += 1;
        }
        let Some(written) =
            type_text::last(&source[from..behind]).filter(|text| csharp || text.contains('<'))
        else {
            continue;
        };
        let written = facts::normalize_space(written);
        let place = behind - written.len().min(behind);
        let local = named
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .find(|&index| {
                let byte = facts.bindings[index].value_byte as usize;
                (place.saturating_sub(LONGEST)..=start).contains(&byte)
                    && byte + LONGEST > start
                    && (byte == start
                        || source
                            .get(byte..start)
                            .is_some_and(|text| !text.contains(';')))
            });
        if let Some(index) = local {
            let byte = facts.bindings[index].value_byte;
            locals.push_str(&format!("{byte}\t{name}\t{written}\n"));
            continue;
        }
        let owner = scopes.at(start);
        if let Some(class) = owner.filter(|&class| facts.symbols[class as usize].kind().is_type()) {
            fields.push_str(&format!("{class}\t{name}\t{written}\n"));
        }
    }
    let kinds = [
        (SourceIdentityKind::WrittenFields, fields),
        (SourceIdentityKind::WrittenLocals, locals),
    ];
    let added: Vec<SourceIdentity> = kinds
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(kind, identity)| SourceIdentity {
            kind,
            index: 0,
            identity,
        })
        .collect();
    if !added.is_empty() {
        super::call_arguments::push_all(facts, added);
    }
}

/// Adds the parameters without a written type of the lambdas of a Java file, each bound to its
/// place in the call that takes the lambda: `rows.forEach(row -> row.go())`.
pub(super) fn add_lambdas(source: &str, texts: &Texts, spans: &Spans, facts: &mut Facts) {
    /// A bracket in work: the name of the call in front of it and the arguments so far.
    struct Open<'t> {
        callee: &'t str,
        arguments: usize,
        /// Its first lambda parameter whose body has not ended.
        lambdas: usize,
    }
    let bytes = source.as_bytes();
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let scopes = Scopes::new(spans);
    let mut open: Vec<Open<'_>> = Vec::new();
    let mut found: Vec<Binding> = Vec::new();
    // The body of a lambda ends with its argument.
    let finish = |found: &mut Vec<Binding>, from: usize, at: usize| {
        for binding in found.iter_mut().skip(from).rev() {
            if let Some(body) = &mut binding.visibility
                && body.end == u32::MAX
            {
                body.end = at as u32;
            }
        }
    };
    let (mut at, mut line) = (0, 1_u32);
    while at < bytes.len() {
        match bytes[at] {
            b'\n' => line += 1,
            b'"' | b'\'' | b'/' => {
                if let Some(text) = texts.around(at) {
                    line += memchr::memchr_iter(b'\n', &bytes[at..text.end]).count() as u32;
                    at = text.end;
                    continue;
                }
            }
            b'(' | b'[' | b'{' => {
                let before = source[..at].trim_end();
                let start = before.rfind(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
                let callee = &before[start.map_or(0, |at| {
                    at + before[at..].chars().next().map_or(1, char::len_utf8)
                })..];
                open.push(Open {
                    callee: if bytes[at] == b'(' { callee } else { "" },
                    arguments: 0,
                    lambdas: found.len(),
                });
            }
            b')' | b']' | b'}' => {
                if let Some(ended) = open.pop() {
                    finish(&mut found, ended.lambdas, at);
                }
            }
            // The commas of `new HashMap<String, Row>()` separate no arguments.
            b'<' if at > 0 && word(bytes[at - 1]) => {
                if let Some(end) = type_arguments(&bytes[at..]) {
                    at += end;
                    continue;
                }
            }
            b',' => {
                if let Some(open) = open.last_mut() {
                    open.arguments += 1;
                    let from = std::mem::replace(&mut open.lambdas, found.len());
                    finish(&mut found, from, at);
                }
            }
            b'-' if bytes.get(at + 1) == Some(&b'>') => {
                let names = parameters(source, at);
                let call = open.last().filter(|open| !open.callee.is_empty());
                // `(Handler<Row>) row -> ..` and `Handler<Row> run = row -> ..` state the type.
                let taker = names
                    .first()
                    .and_then(|&first| stated_function(&source[..first]))
                    .map(|written| format!("={written},{}0", facts::STEP_CLOSURE_PARAMETER))
                    .or_else(|| {
                        let step = facts::STEP_CLOSURE_PARAMETER;
                        call.map(|call| format!("{},{step}{}", call.callee, call.arguments))
                    });
                if let Some(taker) = taker {
                    for (place, start) in names.into_iter().enumerate() {
                        let end = source[start..]
                            .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                            .map_or(source.len(), |end| start + end);
                        found.push(Binding {
                            scope: scopes.at(start),
                            name: source[start..end].into(),
                            type_name: format!("{}{taker}x{place}", facts::CHAIN_QUALIFIER_PREFIX)
                                .into(),
                            line,
                            visibility: Some(at as u32 + 2..u32::MAX),
                            value_byte: start as u32,
                            declared: false,
                        });
                    }
                }
                at += 1;
            }
            _ => {}
        }
        at += 1;
    }
    finish(&mut found, 0, bytes.len());
    facts.bindings.extend(found);
}

/// The type of the function that a lambda behind `before` is: of the cast in front of it or of the
/// variable that it is given to.
fn stated_function(before: &str) -> Option<&str> {
    let before = before.trim_end();
    // `(a, b) ->`
    let before = before.strip_suffix('(').unwrap_or(before).trim_end();
    let is_type = |text: &str| {
        let head = text.split('<').next().unwrap_or(text);
        let last = head.rsplit('.').next().unwrap_or(head);
        last.starts_with(|ch: char| ch.is_uppercase())
            && head
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
    };
    if let Some(cast) = before.strip_suffix(')') {
        let written = cast[cast.rfind('(')? + 1..].trim();
        return is_type(written).then_some(written);
    }
    let named = before.strip_suffix('=')?.trim_end();
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let written = named.trim_end_matches(word);
    if written.len() == named.len() || !written.ends_with([' ', '\n']) {
        return None;
    }
    let written = written.trim_end();
    let mut depth = 0_usize;
    let start = written
        .char_indices()
        .rev()
        .take(LONGEST)
        .take_while(|&(_, ch)| {
            depth += usize::from(ch == '>');
            let inside = depth > 0;
            depth -= usize::from(ch == '<' && inside);
            inside || word(ch) || ch == '.'
        })
        .last()?
        .0;
    let written = &written[start..];
    is_type(written).then_some(written)
}

/// The length of `<String, List<Row>>` at the start; nothing for a comparison.
fn type_arguments(text: &[u8]) -> Option<usize> {
    let mut depth = 0_usize;
    for (at, &byte) in text.iter().take(LONGEST).enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ if byte.is_ascii_alphanumeric()
                || byte.is_ascii_whitespace()
                || byte >= 0x80
                || matches!(byte, b'_' | b'.' | b',' | b'?' | b'[' | b']' | b'&' | b'@') => {}
            _ => return None,
        }
    }
    None
}

/// Where the names in front of the arrow of a lambda start: `row`, `(row, cell)`; none of
/// `(Row row)`, whose types are written.
fn parameters(source: &str, arrow: usize) -> Vec<usize> {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let start = |text: &str| {
        text.char_indices()
            .rev()
            .take_while(|&(_, ch)| word(ch))
            .last()
            .map(|(at, _)| at)
    };
    let before = source[..arrow].trim_end();
    let Some(list) = before.strip_suffix(')') else {
        return start(before).into_iter().collect();
    };
    let Some(open) = list.rfind('(') else {
        return Vec::new();
    };
    let (mut at, mut names) = (open + 1, Vec::new());
    for name in list[open + 1..].split(',') {
        let plain = name.trim();
        if plain.is_empty() || !plain.chars().all(word) {
            return Vec::new();
        }
        names.push(at + (name.len() - name.trim_start().len()));
        at += name.len() + 1;
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &str) -> Facts {
        let mut facts = Facts::default();
        let texts = Texts::read(source);
        add_lambdas(source, &texts, &Vec::new(), &mut facts);
        add(source, &texts, &Vec::new(), false, &mut facts);
        facts
    }

    #[test]
    fn lambdas_know_the_call_that_takes_them() {
        for (source, expected) in [
            (
                "rows.each(row -> row.go());",
                vec![("row", "each", "0x0", " row.go()")],
            ),
            (
                "a.put(new M<A, B>(), 1, (k, v) -> { k.go(); }, 2);",
                vec![
                    ("k", "put", "2x0", " { k.go(); }"),
                    ("v", "put", "2x1", " { k.go(); }"),
                ],
            ),
            ("f(\"a, (b\", (Row row) -> 1);", vec![]),
            (
                "f((M<A, B>) (k, v) -> k.go());",
                vec![
                    ("k", "=M<A, B>", "0x0", " k.go()"),
                    ("v", "=M<A, B>", "0x1", " k.go()"),
                ],
            ),
            (
                "final a.M<A> m = k -> k.go();",
                vec![("k", "=a.M<A>", "0x0", " k.go();")],
            ),
            ("m = k -> k.go();", vec![]),
            ("switch (a) { case B -> c(); }", vec![]),
            (
                "f(a -> g(b -> b), 1);",
                vec![("a", "f", "0x0", " g(b -> b)"), ("b", "g", "0x0", " b")],
            ),
        ] {
            let facts = read(source);
            let found: Vec<(&str, String, &str)> = facts
                .bindings
                .iter()
                .map(|binding| {
                    let range = binding.visibility.clone().unwrap_or_default();
                    let body = &source[range.start as usize..range.end as usize];
                    (binding.name.as_str(), binding.type_name.to_string(), body)
                })
                .collect();
            let expected: Vec<(&str, String, &str)> = expected
                .into_iter()
                .map(|(name, callee, place, body)| {
                    (
                        name,
                        format!("{}{callee},#arg{place}", facts::CHAIN_QUALIFIER_PREFIX),
                        body,
                    )
                })
                .collect();
            assert_eq!(found, expected, "{source}");
        }
    }

    #[test]
    fn any_text_is_read() {
        let source = "é.f<Ü, ö>(\"(\", (é, ü) -> { é[1] -> '\\'' }, ü -> ü) Map<é, List<ü>>[] ö = 1; // -> <a>\n";
        for (cut, _) in source.char_indices() {
            for text in [&source[..cut], &source[cut..]] {
                read(text);
            }
        }
        let started = std::time::Instant::now();
        for text in ["f(a -> ", "Map<A, B> a, ", "<", "f(a, ", "(a) -> ", "a<b, "] {
            read(&text.repeat(20_000));
        }
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }
}
