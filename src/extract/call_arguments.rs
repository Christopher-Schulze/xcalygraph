//! The form of the arguments of a call in Java, C#, Kotlin, Scala and Groovy: what the text alone tells about their types. The
//! resolver tells overloads apart by them (`crate::resolve::overloads`).

use super::constant_reads::Scopes;
use super::engine::{Spans, tidy_brackets, type_name, without_comments};
use crate::domain::facts::{
    self, Binding, Facts, Fields, NO_BYTE, RefKind, SourceIdentity, SourceIdentityKind, Symbol,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastMap;

/// More arguments than any overload needs to be told apart.
const ARGUMENTS: usize = 32;
/// Brackets, conditions and operands inside each other that are read; nothing is known of more.
const DEPTH: usize = 32;
/// The length of the head of a `for` that is looked back for.
const LOOP_HEAD: usize = 400;
/// The length of type arguments that are read. A longer `<` is a comparison.
const TYPE_ARGUMENTS: usize = 512;

/// The types of C# that are never nothing without a `?`, whatever the file defines.
const NUMBERS: [&str; 13] = [
    "bool", "byte", "char", "decimal", "double", "float", "int", "long", "sbyte", "short", "uint",
    "ulong", "ushort",
];

/// The language of an argument and how deep the part of it that is read stands.
#[derive(Clone, Copy)]
struct Reader {
    file_type: FileType,
    depth: usize,
}

impl Reader {
    fn new(file_type: FileType) -> Self {
        Self {
            file_type,
            depth: 0,
        }
    }

    fn read(self, argument: &str) -> String {
        match self.file_type {
            FileType::CSharp => csharp_form(argument, self),
            FileType::Kotlin | FileType::Scala | FileType::Groovy => other_form(argument, self),
            _ => form(argument, self),
        }
    }

    /// The form of a part of an argument.
    fn part(self, text: &str) -> String {
        if self.depth == DEPTH {
            return "?".to_owned();
        }
        let inner = Self {
            depth: self.depth + 1,
            ..self
        };
        inner.read(text)
    }
}

/// Adds one file-level identity with a line `byte<TAB>form,form` per call that has a telling
/// argument: `=String` for a known type (`=?[]` for some array), `@row.name()` for a path of
/// variables, fields and calls, `null`, `->` for a lambda or method reference (`->2` with its
/// parameters) and `?` for anything else. `a|b` is one of both (`c ? a : b`), `+a+b` the result
/// of an arithmetic operator. `=#5` is a number of C# or Kotlin with its value, `@n?` a variable
/// of C# that is declared as `int? n`, `=Func<A&B>` a function, `@n??` one that `??` follows. `name:` in front of a form is
/// the parameter that a named argument picks, `<2>` in front of all forms counts the type
/// arguments of a C# call, `<1 Row>` names them. `made` has the classes of `new(..)` by its place. `=Class<Row>` is `Row.class`.
pub(super) fn add(
    file_type: FileType,
    source: &str,
    texts: &Texts,
    spans: &Spans,
    facts: &mut Facts,
    made: &[(u32, String)],
) {
    let reader = Reader::new(file_type);
    // `rows.each(1) { row -> }` passes the lambda behind the brackets as the last argument.
    let trailing = matches!(file_type, FileType::Kotlin | FileType::Groovy);
    let (mut lines, mut chains) = (String::new(), String::new());
    let csharp = file_type == FileType::CSharp;
    let arrays = Arrays::read(
        source,
        file_type,
        texts,
        spans,
        &facts.symbols,
        &facts.bindings,
    );
    if matches!(file_type, FileType::Java | FileType::CSharp) {
        arrays.type_fields(&mut facts.fields, file_type == FileType::CSharp);
    }
    for reference in &mut facts.refs {
        if reference.kind != RefKind::Call || reference.byte == NO_BYTE {
            continue;
        }
        // `new Store<Row> { Name = "a" }`
        if csharp
            && reference.arity == facts::NO_ARITY
            && let Some(rest) = source.get(reference.byte as usize + reference.name.len()..)
            && rest.starts_with('<')
            && let Some(end) = group(rest)
        {
            let types = type_arguments(
                &format!("{}{}(", reference.name, &rest[..end]),
                &reference.name,
            );
            if !types.is_empty() {
                lines.push_str(&format!("{}\t<{types}>\n", reference.byte));
            }
        }
        if usize::from(reference.arity) > ARGUMENTS {
            continue;
        }
        let rest = source.get(reference.byte as usize..);
        if file_type == FileType::Java
            && reference.qualifier.is_none()
            && reference.name.starts_with(char::is_uppercase)
            && source
                .get(..reference.byte as usize)
                .is_some_and(|before| !before.trim_end().ends_with("new"))
        {
            reference.qualifier = Some(facts::JAVA_BARE.into());
        }
        let made = made
            .binary_search_by_key(&reference.byte, |(byte, _)| *byte)
            .ok()
            .map(|at| made[at].1.as_str());
        let name = made.map_or(&*reference.name, |_| "new");
        if let Some(next) = rest.and_then(|rest| next_call(rest, name)) {
            let call = reference.byte as usize + next;
            chains.push_str(&format!("{call}\t{}\n", reference.byte));
        }
        // Neither the body of `class Own : Row(1) {` nor the next line is an argument.
        if trailing
            && !reference.name.starts_with(char::is_uppercase)
            && rest
                .and_then(|rest| opening(rest, name))
                .is_some_and(takes_block)
        {
            reference.arity += 1;
        }
        let types = match made {
            Some(class) => type_arguments(&format!("{class}("), &reference.name),
            None => rest
                .filter(|_| csharp)
                .map_or_else(String::new, |rest| type_arguments(rest, name)),
        };
        if reference.arity == 0 {
            if !types.is_empty() {
                lines.push_str(&format!("{}\t<{types}>\n", reference.byte));
            }
            continue;
        }
        let forms = rest
            .and_then(|rest| opening(rest, name))
            .and_then(|rest| arguments(rest, reader));
        let mut forms = match forms {
            Some(forms) => forms,
            None if trailing && reference.arity == 1 => vec!["->".to_owned()],
            None => continue,
        };
        if trailing && forms.len() + 1 == usize::from(reference.arity) {
            forms.push("->".to_owned());
        }
        for form in &mut forms {
            *form = arrays.settle(&facts.symbols, reference.scope, reference.byte, form);
        }
        if forms.len() != usize::from(reference.arity)
            || types.is_empty() && forms.iter().all(|form| form == "?")
        {
            continue;
        }
        lines.push_str(&reference.byte.to_string());
        lines.push('\t');
        if !types.is_empty() {
            lines.push_str(&format!("<{types}>"));
        }
        lines.push_str(&forms.join(","));
        lines.push('\n');
    }
    push(facts, SourceIdentityKind::CallArguments, lines);
    push(facts, SourceIdentityKind::CallChains, chains);
}

/// The texts and comments of a file in order, whose words mean nothing.
pub(super) struct Texts(Vec<std::ops::Range<usize>>);

impl Texts {
    pub(super) fn read(source: &str) -> Self {
        let bytes = source.as_bytes();
        let mut found = Vec::new();
        let mut at = 0;
        while let Some(next) = memchr::memchr3(b'"', b'\'', b'/', &bytes[at..]) {
            let start = at + next;
            let rest = &source[start..];
            let end = |mark: &str| rest.find(mark).map_or(rest.len(), |end| end + mark.len());
            let length = match (bytes[start], bytes.get(start + 1)) {
                (b'/', Some(b'/')) => end("\n"),
                (b'/', Some(b'*')) => end("*/"),
                (b'/', _) => 1,
                // `@"C:\"` of C# ends at the first quote that is not doubled.
                (b'"', _)
                    if source[..start].ends_with(['@']) || source[..start].ends_with("@$") =>
                {
                    verbatim(rest)
                }
                _ => string(rest).unwrap_or(1),
            };
            if length > 1 {
                found.push(start..start + length);
            }
            at = start + length;
        }
        Self(found)
    }

    /// The text or comment around a place.
    pub(super) fn around(&self, at: usize) -> Option<&std::ops::Range<usize>> {
        let before = self.0.partition_point(|text| text.start <= at);
        let text = self.0.get(before.checked_sub(1)?)?;
        text.contains(&at).then_some(text)
    }

    /// The places of a mark in the code of a file.
    fn marks<'t>(&'t self, source: &'t str, mark: &'t str) -> impl Iterator<Item = usize> + 't {
        crate::domain::places::places(source, mark)
            .map(|(at, _)| at)
            .filter(move |&at| self.around(at).is_none())
    }
}

/// The length of the text of C# at the start in which `""` is a quote.
fn verbatim(text: &str) -> usize {
    let mut at = 1;
    while let Some(quote) = text.get(at..).and_then(|rest| rest.find('"')) {
        at += quote + 1;
        if !text[at..].starts_with('"') {
            return at;
        }
        at += 1;
    }
    text.len()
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

pub(super) fn push(facts: &mut Facts, kind: SourceIdentityKind, lines: String) {
    if !lines.is_empty() {
        let identity = SourceIdentity {
            kind,
            index: 0,
            identity: lines,
        };
        push_all(facts, vec![identity]);
    }
}

pub(super) fn push_all(facts: &mut Facts, added: Vec<SourceIdentity>) {
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    identities.extend(added);
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

/// Characters that a signature keeps (`facts::clip`).
const SIGNATURE: usize = 160;

/// Adds the header with all names, type arguments and default values for each method whose signature
/// had to do without them: overloads are told apart by what stands there.
pub(super) fn add_parameters(source: &str, spans: &Spans, facts: &mut Facts) {
    let mut added = Vec::new();
    for (index, (symbol, &(start, end))) in facts.symbols.iter().zip(spans).enumerate() {
        let Some(text) = source
            .get(start..end)
            .filter(|_| symbol.kind().is_callable())
        else {
            continue;
        };
        // A header that ends before the limit is whole.
        let near = &text.as_bytes()[..text.len().min(SIGNATURE)];
        let clause = bounds(text, &symbol.name).filter(|_| !symbol.signature.contains(" where "));
        if clause.is_none()
            && memchr::memchr2(b'{', b';', near).is_some()
            && !symbol.signature.contains('…')
        {
            continue;
        }
        let list = list_open(text, &symbol.name)
            .and_then(|open| text[open..].get(..brackets(&text[open..])?));
        let Some(list) = list else {
            continue;
        };
        let list = tidy_brackets(&facts::normalize_space(&without_comments(list)));
        if clause.is_none() && symbol.signature.contains(&list) {
            continue;
        }
        let clause = clause.map_or_else(String::new, |clause| format!(" {clause}"));
        let head = list_open(&symbol.signature, &symbol.name)
            .map_or(symbol.name.as_str(), |open| &symbol.signature[..open]);
        if let Ok(index) = u32::try_from(index) {
            added.push(SourceIdentity {
                kind: SourceIdentityKind::Parameters,
                index,
                identity: format!("{head}{list}{clause}"),
            });
        }
    }
    if !added.is_empty() {
        push_all(facts, added);
    }
}

/// `where T : IRow` behind the parameters of a method of C#, which mostly has a line of its own.
fn bounds(text: &str, name: &str) -> Option<String> {
    const LONGEST: usize = 1024;
    let near = &text[..text.len().min(LONGEST)
        - (0..4)
            .find(|less| text.is_char_boundary(text.len().min(LONGEST) - less))
            .unwrap_or_default()];
    let end = near.find("where ").and_then(|at| {
        let ends = ["{", ";", "=>"]
            .iter()
            .filter_map(|sign| near[at..].find(sign));
        ends.min().map(|end| at + end)
    })?;
    let open = list_open(near, name)?;
    let behind = open + brackets(near.get(open..end)?)?;
    let clause = super::engine::without_directives(near.get(behind..end)?);
    let clause = clause.trim();
    clause
        .starts_with("where ")
        .then(|| facts::normalize_space(clause))
}

/// Adds for each class of C# the types that become another one without a cast, a line
/// `from<TAB>to` per `public static implicit operator Key(string text)`.
pub(super) fn add_conversions(source: &str, texts: &Texts, spans: &Spans, facts: &mut Facts) {
    let scopes = Scopes::new(spans);
    let mut classes: std::collections::BTreeMap<u32, String> = Default::default();
    for at in texts.marks(source, "implicit operator ") {
        let written = &source[at + "implicit operator ".len()..];
        let Some((to, behind)) = written.split_once('(') else {
            continue;
        };
        let from = behind.split([')', ',']).next().unwrap_or_default().trim();
        let from = from.rsplit_once(' ').map_or(from, |(from, _)| from);
        let mut class = scopes.at(at);
        while let Some(symbol) = class.and_then(|class| facts.symbols.get(class as usize))
            && !symbol.kind().is_type()
        {
            class = symbol.parent;
        }
        let (from, to) = (type_name(from), type_name(to));
        if let Some(class) = class {
            let line = format!("{}\t{}\n", csharp_type(&from), csharp_type(&to));
            classes.entry(class).or_default().push_str(&line);
        }
    }
    let added = classes.into_iter().map(|(index, identity)| SourceIdentity {
        kind: SourceIdentityKind::Conversions,
        index,
        identity,
    });
    let added: Vec<SourceIdentity> = added.collect();
    if !added.is_empty() {
        push_all(facts, added);
    }
}

/// A declaration without what stands in front of it: `[Obsolete("See Load(int)")]` of C# and
/// `@Named("load(a)")` hold the name of a method, `#endif` is no part of it.
pub(crate) fn behind_attributes(declaration: &str) -> &str {
    let mut text = declaration.trim_start();
    loop {
        let rest = if text.starts_with('[') {
            brackets(text).map(|end| &text[end..])
        } else if let Some(name) = text
            .strip_prefix('@')
            .filter(|rest| !rest.starts_with("interface"))
        {
            let name = name.trim_start_matches(|ch| is_word(ch) || ch == '.');
            if name.starts_with('(') {
                brackets(name).map(|end| &name[end..])
            } else {
                Some(name)
            }
        } else {
            text.strip_prefix("#endif")
        };
        match rest {
            Some(rest) if rest.len() < text.len() => text = rest.trim_start(),
            _ => return text,
        }
    }
}

/// Where the parameter list of the declaration of a method opens: `load(int a)`, `of<T>(T a)`.
fn list_open(text: &str, name: &str) -> Option<usize> {
    let skipped = text.len() - behind_attributes(text).len();
    let text = &text[skipped..];
    let (_, end) = crate::domain::places::places(text, name)
        .map(|(at, _)| (at, at + name.len()))
        .find(|&(at, end)| {
            end > at
                && !text[..at].ends_with(is_word)
                && text[end..].trim_start().starts_with(['(', '<', '['])
        })?;
    // `Load<[Known(Rows)] T>(..)`
    let types = if text[end..].starts_with('<') {
        group(&text[end..]).unwrap_or_default()
    } else {
        0
    };
    let behind = end + types;
    Some(skipped + behind + text[behind..].find('(')?)
}

/// Adds a binding for each name that a handler or a test of a type declares: `catch (Row row)`,
/// `value instanceof Row row`, `value is Row row`, `case Row row:` and `Row row => 1`. A name of
/// a handler ends with its block, any other with the block around it. In Java also for
/// `var row = store.rows().first();`, which only the called method types.
pub(super) fn add_names(
    file_type: FileType,
    source: &str,
    texts: &Texts,
    spans: &Spans,
    facts: &mut Facts,
) {
    let csharp = file_type == FileType::CSharp;
    let test = if csharp { " is " } else { " instanceof " };
    // Where the name starts, its type, where it is seen.
    let mut names: Vec<(usize, &str, String, std::ops::Range<usize>)> = Vec::new();
    for mark in ["catch", test, "case ", "for"] {
        if mark == "for" && !csharp {
            continue;
        }
        for at in texts.marks(source, mark) {
            if mark != test && source[..at].ends_with(is_word) {
                continue;
            }
            let rest = source[at + mark.len()..].trim_start();
            let rest = if matches!(mark, "catch" | "for") {
                rest.strip_prefix('(')
            } else {
                Some(rest)
            };
            let Some((class, name, behind)) = rest.and_then(typed_name) else {
                continue;
            };
            let from = source.len() - behind.len();
            let next = behind.trim_start();
            let end = match mark {
                "catch" => next.strip_prefix(')').and_then(|next| {
                    let block = &next[next.find('{')?..];
                    Some(only(from..source.len() - block.len() + brackets(block)?))
                }),
                // `for (long i = 0; i < size; i++) rows.Add(i);`
                "for" => (class != "var" && next.starts_with(['=', ',', ';'])).then(|| {
                    let open = at + source[at..].find('(').unwrap_or_default();
                    let body = open + brackets(&source[open..]).unwrap_or_default();
                    only(from..body + statement(&source[body..], 0))
                }),
                "case " => ["->", "=>", ":", "when", "&&"]
                    .iter()
                    .any(|sign| next.starts_with(sign))
                    .then(|| {
                        // `case Row row -> row.go();` in Java
                        let body = next.strip_prefix("->").filter(|_| !csharp);
                        let end = body.map_or(from + block_end(behind), |body| {
                            source.len() - body.len() + statement(body, 0)
                        });
                        only(from..end)
                    }),
                _ => Some(tested(source, texts, at, from, csharp)),
            };
            for seen in end.into_iter().flatten() {
                let start = from - name.len();
                names.push((start, name, class.clone(), seen));
            }
        }
    }
    for at in texts.marks(source, "=>").filter(|_| csharp) {
        let head = source[..at].trim_end();
        let name = last_word(head);
        let class = head[..head.len() - name.len()].trim_end();
        let before = class.trim_end_matches(|ch: char| is_word(ch) || ch == '.');
        // `value switch { Row row => 1, Cell cell => 2 }`
        let arm = before.trim_end().ends_with(['{', ',']);
        let class = &class[before.len()..];
        let word = |text: &str| text.starts_with(|ch: char| ch.is_alphabetic() || ch == '_');
        if arm && word(name) && word(class) && !matches!(class, "async" | "static" | "not") {
            let end = at + block_end(&source[at..]);
            let start = head.len() - name.len();
            names.push((start, name, type_name(class), start..end));
        }
    }
    for at in texts.marks(source, "var ").filter(|_| !csharp) {
        let rest = source[at + 4..].trim_start();
        let name = &rest[..rest.find(|ch| !is_word(ch)).unwrap_or(rest.len())];
        let value = rest[name.len()..].trim_start().strip_prefix('=');
        let Some(value) = value.filter(|_| !source[..at].ends_with(is_word)) else {
            continue;
        };
        let called = path(value[..statement_end(value)].trim());
        // `var row = load()` alone is a binding of the grammar.
        let called = called
            .filter(|path| path.contains('.') && path.ends_with("()") && !path.contains("[]"));
        if let Some(called) = called.filter(|_| !name.is_empty()) {
            let start = source.len() - rest.len();
            let end = start + block_end(&source[start..]);
            names.push((start, name, called, start..end));
        }
    }
    names.sort_unstable_by_key(|(start, ..)| *start);
    let scopes = Scopes::new(spans);
    let (mut line, mut counted) = (1, 0);
    for (start, name, class, seen) in names {
        line += memchr::memchr_iter(b'\n', &source.as_bytes()[counted..start]).count();
        counted = start;
        let (Ok(byte), Ok(from), Ok(to), Ok(line)) = (
            u32::try_from(start),
            u32::try_from(seen.start),
            u32::try_from(seen.end),
            u32::try_from(line),
        ) else {
            return;
        };
        let declared = !class.ends_with("()");
        facts.bindings.push(Binding {
            scope: scopes.at(start),
            name: name.into(),
            type_name: class.into(),
            line,
            visibility: Some(from..to),
            value_byte: byte,
            // The result of a call is no written type.
            declared,
        });
    }
}

/// The type and the name at the start of `Row<Cell> row)`, and the text behind it. `A | B row`
/// has no single type.
fn typed_name(text: &str) -> Option<(String, &str, &str)> {
    let mut rest = text;
    let mut types = 0;
    let mut written;
    loop {
        rest = rest.trim_start();
        for word in ["final ", "not "] {
            rest = rest.strip_prefix(word).unwrap_or(rest).trim_start();
        }
        let start = rest;
        let end = rest
            .find(|ch| !(is_word(ch) || ch == '.'))
            .unwrap_or(rest.len());
        if end == 0 || rest.starts_with(|ch: char| ch.is_ascii_digit()) {
            return None;
        }
        rest = &rest[end..];
        if rest.starts_with('<') {
            rest = &rest[angle(rest)?..];
        }
        rest = rest.trim_start_matches("[]");
        written = &start[..start.len() - rest.len()];
        types += 1;
        rest = rest.trim_start();
        // `Row { Id: 1 } row`
        if rest.starts_with(['{', '(']) {
            rest = rest[brackets(rest)?..].trim_start();
        }
        match rest.strip_prefix('|') {
            Some(behind) if !behind.starts_with('|') => rest = behind,
            _ => break,
        }
    }
    let end = rest.find(|ch| !is_word(ch)).unwrap_or(rest.len());
    let name = &rest[..end];
    let keyword = matches!(
        name,
        "and" | "as" | "in" | "instanceof" | "is" | "or" | "switch" | "when" | "with"
    );
    if keyword || !name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_') {
        return None;
    }
    let class = if types == 1 {
        type_name(written)
    } else {
        facts::PATTERN_BINDING.to_owned()
    };
    Some((class, name, &rest[end..]))
}

/// A list of one range.
fn only<T>(range: std::ops::Range<T>) -> Vec<std::ops::Range<T>> {
    std::iter::once(range).collect()
}

/// Where the name that `value instanceof Row row` declares is seen in Java: in the rest of the
/// condition and the statement under it. Under `!` it is seen where the test failed: in the `else`
/// and, if the statement leaves, behind it. `value is Row row` of C# is seen in the whole block,
/// but no further than the loop or the lambda whose head or value it stands in.
fn tested(
    source: &str,
    texts: &Texts,
    test: usize,
    from: usize,
    csharp: bool,
) -> Vec<std::ops::Range<usize>> {
    let bytes = source.as_bytes();
    let (mut depth, mut negated, mut head, mut at) = (0_usize, false, false, test);
    // The brackets around the test that were left.
    let mut inner = test..from;
    let condition = loop {
        let Some(before) = at.checked_sub(1) else {
            break None;
        };
        at = before;
        if let Some(text) = texts.around(at) {
            at = text.start;
            continue;
        }
        // `for (;o instanceof Row row;)` has its head on one line, more or less.
        if head && test - at > LOOP_HEAD {
            break None;
        }
        match bytes[at] {
            b'=' if csharp && depth == 0 && !head && bytes.get(at + 1) == Some(&b'>') => {
                return only(from..from + end_at(&source[from..], b",;)]}"));
            }
            b'}' if csharp && depth == 0 => break None,
            b')' | b']' | b'}' => depth += 1,
            b'(' if depth == 0 => {
                let before = source[..at].trim_end();
                let word = last_word(before);
                if head && word != "for" {
                    break None;
                }
                if csharp {
                    if matches!(word, "while" | "for") {
                        break Some((word, at));
                    }
                    continue;
                }
                let Some(length) = brackets(&source[at..]) else {
                    return Vec::new();
                };
                let level = &source[at + 1..at + length - 1];
                let place = inner.start.saturating_sub(at + 1)..inner.end - at - 1;
                if let Some(end) = lost(level, place, negated) {
                    return only(from..at + 1 + end);
                }
                let grouped = ["", "return", "assert", "yield", "throw"].contains(&word);
                if !grouped {
                    break Some((word, at));
                }
                negated ^= before.ends_with('!');
                inner = at..at + length;
            }
            b'(' | b'[' | b'{' if depth > 0 => depth -= 1,
            b'[' | b'{' => break None,
            b';' if depth == 0 => head = true,
            _ => {}
        }
    };
    let whole = |text: &str| source.len() - text.len();
    let Some((word, open)) = condition else {
        if csharp {
            return only(from..from + block_end(&source[from..]));
        }
        return only(from..from + statement_end(&source[from..]));
    };
    let Some(length) = brackets(&source[open..]) else {
        return Vec::new();
    };
    if !matches!(word, "if" | "while" | "for") {
        // The argument of a call is all of it.
        return only(from..open + length);
    }
    let body = &source[open + length..];
    let under = statement(body, 0);
    let behind = &body[under..];
    if csharp || !negated {
        return only(from..whole(behind));
    }
    let mut seen = only(from..whole(body));
    let other = behind[blank(behind)..].strip_prefix("else");
    let other = other.filter(|other| !other.starts_with(is_word) && word == "if");
    if word == "while" || leaves(&body[..under], 0) {
        seen.push(whole(behind)..whole(behind) + block_end(behind));
    } else if let Some(other) = other {
        seen.push(whole(other)..whole(other) + statement(other, 0));
    }
    seen
}

/// Where a name that `value instanceof Row row` declares ends inside of a condition, if the condition
/// as a whole does not declare it: `a && b` does where both hold, `a || b` where both fail. `place`
/// is the part of the condition with the test, `negated` tells that the name is seen where it fails.
fn lost(condition: &str, place: std::ops::Range<usize>, negated: bool) -> Option<usize> {
    let signs = operators(condition)?;
    let mut others = signs.iter().filter(|(_, sign)| *sign == "||");
    if !negated {
        let behind = signs
            .iter()
            .find(|(at, sign)| *sign == "||" && *at >= place.end);
        let end = behind.map_or(condition.len(), |(at, _)| *at);
        return others.next().map(|_| end);
    }
    let from = others
        .clone()
        .rfind(|(at, _)| *at < place.start)
        .map_or(0, |(at, _)| *at);
    let to = others
        .find(|(at, _)| *at >= place.end)
        .map_or(condition.len(), |(at, _)| *at);
    let both = |(at, sign): &(usize, &str)| *sign == "&&" && (from..to).contains(at);
    signs.iter().any(both).then_some(place.end)
}

/// Whether nothing runs behind a statement of Java: `return;`, `{ log(); throw e; }`,
/// `if (a) return; else throw e;`.
fn leaves(text: &str, depth: usize) -> bool {
    let mut last = text.trim();
    if let Some(inner) = last
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    {
        let mut rest = inner;
        last = "";
        while blank(rest) < rest.len() {
            rest = &rest[blank(rest)..];
            let length = statement(rest, 0).max(1);
            last = rest.get(..length).unwrap_or(rest);
            rest = rest.get(length..).unwrap_or_default();
        }
    }
    let word = &last[..last.find(|ch| !is_word(ch)).unwrap_or(last.len())];
    if depth < DEPTH && last.starts_with('{') {
        return leaves(last, depth + 1);
    }
    if depth < DEPTH && word == "if" {
        let head = word.len() + blank(&last[word.len()..]);
        let Some(length) = brackets(&last[head..]) else {
            return false;
        };
        let body = &last[head + length..];
        let (under, behind) = body.split_at(statement(body, 0));
        let other = behind[blank(behind)..].strip_prefix("else");
        return other.is_some_and(|other| leaves(other, depth + 1)) && leaves(under, depth + 1);
    }
    matches!(word, "break" | "continue" | "return" | "throw" | "yield")
}

/// The length of the blanks and comments at the start.
fn blank(text: &str) -> usize {
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        let end = if rest.starts_with("//") {
            rest.find('\n').map(|end| end + 1)
        } else if rest.starts_with("/*") {
            rest.find("*/").map(|end| end + 2)
        } else {
            return text.len() - rest.len();
        };
        rest = end.map_or("", |end| &rest[end..]);
    }
}

/// The length of the statement of Java at the start with what stands under it.
fn statement(text: &str, depth: usize) -> usize {
    let mut at = 0;
    loop {
        at += blank(&text[at..]);
        let rest = &text[at..];
        if rest.starts_with('{') {
            return at + brackets(rest).unwrap_or(rest.len());
        }
        let word = &rest[..rest.find(|ch| !is_word(ch)).unwrap_or(rest.len())];
        let head = at + word.len() + blank(&rest[word.len()..]);
        let group = text[head..]
            .starts_with('(')
            .then(|| brackets(&text[head..]))
            .flatten();
        match (word, group) {
            ("if", Some(group)) if depth < DEPTH => {
                at = head + group + statement(&text[head + group..], depth + 1);
                let next = at + blank(&text[at..]);
                match text[next..].strip_prefix("else") {
                    Some(other) if !other.starts_with(is_word) => at = text.len() - other.len(),
                    _ => return at,
                }
            }
            ("while" | "for" | "switch" | "synchronized", Some(group)) => at = head + group,
            ("try", _) => {
                at = head + group.unwrap_or(0);
                at += statement(&text[at..], DEPTH);
                loop {
                    let next = at + blank(&text[at..]);
                    let rest = &text[next..];
                    if !rest.starts_with("catch") && !rest.starts_with("finally") {
                        return at;
                    }
                    let Some(block) = rest.find('{') else {
                        return text.len();
                    };
                    let block = next + block;
                    at = block + brackets(&text[block..]).unwrap_or(text.len() - block);
                }
            }
            _ => {
                let end = at + statement_end(rest);
                return end + usize::from(text[end..].starts_with(';'));
            }
        }
    }
}

/// The length of the text up to the `;` that ends the statement.
fn statement_end(text: &str) -> usize {
    end_at(text, b";}")
}

/// The length of the text up to one of the marks outside of brackets, texts and comments.
fn end_at(text: &str, marks: &[u8]) -> usize {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        at += match bytes[at] {
            byte if marks.contains(&byte) => return at,
            b'/' => blank(&text[at..]).max(1),
            b'"' | b'\'' => quoted(text, at).unwrap_or(1),
            b'(' | b'[' | b'{' => brackets(&text[at..]).unwrap_or(1),
            _ => 1,
        };
    }
    at
}

/// The length of the text up to the bracket that closes the block around it.
fn block_end(text: &str) -> usize {
    end_at(text, b"}")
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

/// A declaration of a name that the file makes an array somewhere.
struct Declared<'t> {
    scope: Option<u32>,
    byte: u32,
    /// Pairs of brackets, none for a declaration with another type.
    brackets: usize,
    /// `int? count`
    optional: bool,
    /// `Row` of `Row<Cell>[] rows`.
    element: &'t str,
}

/// The arrays of a file by name: `int[] a`, `int a[]`, `int... a`, and what C# declares as
/// `int? a`. Bindings keep the type of the element alone.
struct Arrays<'t>(FastMap<&'t str, Vec<Declared<'t>>>);

impl<'t> Arrays<'t> {
    fn read(
        source: &'t str,
        file_type: FileType,
        texts: &Texts,
        spans: &Spans,
        symbols: &[Symbol],
        bindings: &[Binding],
    ) -> Self {
        let scopes = Scopes::new(spans);
        let csharp = file_type == FileType::CSharp;
        let place = |start: usize, name: &str| {
            let scope = scopes.at(start);
            // A constant of a class is a symbol itself.
            match scope.and_then(|scope| symbols.get(scope as usize)) {
                Some(own) if *own.name == *name => own.parent,
                _ => scope,
            }
        };
        let mut names: FastMap<&str, Vec<Declared<'_>>> = FastMap::default();
        // `var rows = new Row[3];`
        let made = matches!(file_type, FileType::Java | FileType::CSharp);
        for at in texts.marks(source, "var ").filter(|_| made) {
            let rest = source[at + 4..].trim_start();
            let name = &rest[..rest.find(|ch| !is_word(ch)).unwrap_or(rest.len())];
            let value = rest[name.len()..].trim_start().strip_prefix('=');
            let Some(value) = value
                .map(str::trim_start)
                .filter(|it| it.starts_with("new"))
            else {
                continue;
            };
            let form = Reader::new(file_type).read(&value[..statement_end(value)]);
            let brackets = form.matches("[]").count();
            let element = form.trim_start_matches('=').trim_end_matches("[]");
            // The element as it stands in the file.
            let written = value.find(element).map(|at| &value[at..at + element.len()]);
            if form.starts_with('=') && brackets > 0 && !name.is_empty() {
                let start = source.len() - rest.len();
                names.entry(name).or_default().push(Declared {
                    scope: place(start, name),
                    byte: u32::try_from(start).unwrap_or(NO_BYTE),
                    brackets,
                    optional: false,
                    element: ["String", "Object", "boolean", "char", "double", "int"]
                        .into_iter()
                        .find(|known| *known == element)
                        .or(written)
                        .unwrap_or("?"),
                });
            }
        }
        for mark in ["[]", "..."] {
            for at in texts.marks(source, mark) {
                let before = source[..at].trim_end_matches([' ', '?']);
                if before.ends_with(']') {
                    // `int[][] a` is read at its first brackets.
                    continue;
                }
                let mut behind = &source[at..];
                let mut brackets = 0;
                while let Some(rest) = behind
                    .strip_prefix("[]")
                    .or_else(|| behind.strip_prefix("..."))
                {
                    brackets += 1;
                    behind = rest.trim_start_matches([' ', '?']);
                }
                behind = behind.trim_start();
                let mut name = &behind[..behind.find(|ch| !is_word(ch)).unwrap_or(behind.len())];
                let mut element = last_word(without_types(before));
                // `int a[] =`, no name behind; `(int[]) a` declares nothing.
                let head = before[..before.len() - last_word(before).len()].trim_end();
                if name.is_empty()
                    && behind.starts_with(['=', ';', ',', ')'])
                    && head.ends_with(|ch| is_word(ch) || ch == '>')
                {
                    (name, element) = (element, last_word(without_types(head)));
                }
                if name.is_empty() {
                    continue;
                }
                let start = source.len() - behind.len();
                names.entry(name).or_default().push(Declared {
                    scope: place(start, name),
                    byte: u32::try_from(start).unwrap_or(NO_BYTE),
                    brackets,
                    optional: false,
                    element: match element {
                        "" => "?",
                        _ if csharp => csharp_type(element),
                        _ => element,
                    },
                });
            }
        }
        for at in texts.marks(source, "?").filter(|_| csharp) {
            let element = last_word(&source[..at]);
            let rest = source[at + 1..].trim_start();
            let name = &rest[..rest.find(|ch| !is_word(ch)).unwrap_or(rest.len())];
            let next = rest[name.len()..].trim_start();
            let declares = next.starts_with(['=', ';', ',', ')', '{']) && !next.starts_with("==");
            if declares && !element.is_empty() && !name.is_empty() {
                let start = source.len() - rest.len();
                names.entry(name).or_default().push(Declared {
                    scope: place(start, name),
                    byte: u32::try_from(start).unwrap_or(NO_BYTE),
                    brackets: 0,
                    optional: true,
                    element,
                });
            }
        }
        for binding in bindings {
            if binding.value_byte != NO_BYTE
                && let Some(declared) = names.get_mut(&*binding.name)
            {
                declared.push(Declared {
                    scope: binding.scope,
                    byte: binding.value_byte,
                    brackets: 0,
                    optional: false,
                    element: "?",
                });
            }
        }
        for declared in names.values_mut() {
            declared.sort_unstable_by_key(|it| (it.scope, it.byte, it.brackets, it.optional));
        }
        Self(names)
    }

    /// The declaration that a name means at a place, if its binding misses a part: the last one
    /// before it in the innermost scope that has one.
    fn at(
        &self,
        symbols: &[Symbol],
        scope: Option<u32>,
        byte: u32,
        name: &str,
    ) -> Option<&Declared<'t>> {
        let declared = self.0.get(name)?;
        let mut around = scope;
        loop {
            let from = declared.partition_point(|it| it.scope < around);
            let own = &declared[from..];
            let own = &own[..own.partition_point(|it| it.scope == around)];
            let before = own.partition_point(|it| it.byte <= byte);
            let symbol = around.and_then(|around| symbols.get(around as usize));
            let found = match before.checked_sub(1) {
                Some(last) => own.get(last),
                // A field may stand behind the methods that read it.
                None => own
                    .first()
                    .filter(|_| symbol.is_none_or(|it| it.kind().is_type())),
            };
            if let Some(found) = found {
                return (found.brackets > 0 || found.optional).then_some(found);
            }
            around = symbol?.parent;
        }
    }

    /// A form with what the file knows of its arrays: `=int[]` for `@counts`, `@rows` for
    /// `@rows[]`, whose binding has the type of the element, `=int` for `@rows.length`.
    fn settle(&self, symbols: &[Symbol], scope: Option<u32>, byte: u32, form: &str) -> String {
        if !form.contains('@') {
            return form.to_owned();
        }
        if let Some((name, form)) = form.split_once(':') {
            return format!("{name}:{}", self.settle(symbols, scope, byte, form));
        }
        if form.contains('|') {
            let sides = form.split('|');
            let sides: Vec<String> = sides
                .map(|side| match side.strip_suffix("??") {
                    Some(left) => match self.settle(symbols, scope, byte, left) {
                        left if left == "?" => left,
                        left => left + "??",
                    },
                    None => self.settle(symbols, scope, byte, side),
                })
                .collect();
            return if sides.iter().any(|side| side == "?") {
                "?".to_owned()
            } else {
                sides.join("|")
            };
        }
        if let Some(parts) = form.strip_prefix('+') {
            let parts = parts.split('+');
            let parts: Vec<String> = parts
                .map(|part| self.settle(symbols, scope, byte, part))
                .collect();
            return format!("+{}", parts.join("+"));
        }
        let Some(path) = form.strip_prefix('@') else {
            return form.to_owned();
        };
        // The class of a field tells whether it is an array: `this.rows`, `table.rows[0]`.
        let (first, behind) = path.split_once('.').unwrap_or((path, ""));
        let name = first.trim_end_matches("[]");
        let read = (first.len() - name.len()) / 2;
        let array = self.at(symbols, scope, byte, name);
        match array {
            None if read == 0 => form.to_owned(),
            Some(array) if array.optional => match (read, behind) {
                (0, "") => format!("{form}?"),
                (0, _) => form.to_owned(),
                _ => "?".to_owned(),
            },
            Some(array) if array.brackets == read && behind.is_empty() && array.element != "?" => {
                format!("={}", array.element)
            }
            Some(array) if array.brackets == read && behind.is_empty() => format!("@{name}"),
            Some(array) if array.brackets == read => format!("@{name}.{behind}"),
            Some(array) if read == 0 && behind.is_empty() => {
                format!("={}{}", array.element, "[]".repeat(array.brackets))
            }
            // `rows[0]` of a list, which its declaration tells.
            None => form.to_owned(),
            Some(_) if read == 0 && matches!(behind, "length" | "Length") => "=int".to_owned(),
            Some(_) if read == 0 && behind == "AsSpan()" => "=Span".to_owned(),
            _ => "?".to_owned(),
        }
    }

    /// Gives the fields of a file that are arrays their whole type, `type:Row[]`, which other files
    /// read. C# keeps it anyway, but not that of `int? count`.
    fn type_fields(&self, fields: &mut [Fields], csharp: bool) {
        for group in fields {
            for (name, kind) in group.names.iter().zip(&mut group.types) {
                let declared = name.text().and_then(|name| self.0.get(name));
                let array = declared.into_iter().flatten().find(|it| {
                    it.scope == Some(group.owner)
                        && if csharp {
                            it.optional && NUMBERS.contains(&it.element)
                        } else {
                            it.brackets > 0 && it.element != "?"
                        }
                });
                if let Some(array) = array.filter(|_| !kind.starts_with(facts::FULL_TYPE_PREFIX)) {
                    let pairs = if array.optional {
                        "?".to_owned()
                    } else {
                        "[]".repeat(array.brackets)
                    };
                    *kind = format!("{}{}{pairs}", facts::FULL_TYPE_PREFIX, array.element);
                }
            }
        }
    }
}

/// `Map` of `final Map<String, Row>`.
fn without_types(text: &str) -> &str {
    let mut depth = 0_usize;
    for (at, ch) in text.char_indices().rev() {
        match ch {
            '>' => depth += 1,
            '<' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return text[..at].trim_end();
                }
            }
            ';' | '{' | '}' => return text,
            _ if depth == 0 => return text,
            _ => {}
        }
    }
    text
}

/// The word that ends the text.
fn last_word(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, ch)| is_word(*ch))
        .last()
        .map_or(text.len(), |(at, _)| at);
    &text[start..]
}

/// The number of type arguments of the call `name<A, B>(...)`.
fn type_arguments(text: &str, name: &str) -> String {
    let Some(inside) = opening(text, name) else {
        return String::new();
    };
    let head = text[..text.len() - inside.len() - 1].trim_end();
    let from = crate::domain::places::places(head, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| angle(head[at..].trim_start()) == Some(head[at..].trim_start().len()));
    let list = from.map(|from| head[from..].trim());
    let Some(types) = list.and_then(|list| items(&list[1..list.len() - 1])) else {
        return String::new();
    };
    // `<2 Row Map<Key,Cell>>`, without the names where one is more than that.
    let types: Vec<String> = types
        .iter()
        .map(|name| name.chars().filter(|ch| !ch.is_whitespace()).collect())
        .collect();
    let plain = |name: &String| {
        !name.is_empty()
            && name
                .chars()
                .all(|ch| is_word(ch) || matches!(ch, '.' | '<' | '>' | ',' | '[' | ']'))
    };
    let mut written = types.len().to_string();
    if types.iter().all(plain) {
        for name in types {
            written.push(' ');
            written.push_str(&name);
        }
    }
    written
}

/// The length of the type arguments at the start, `<String, Row[]>`; nothing for a comparison.
fn angle(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (at, ch) in text.char_indices().take(TYPE_ARGUMENTS) {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            '.' | ',' | '?' | '[' | ']' | '(' | ')' | '@' | ' ' | '\n' | '\r' | '\t' => {}
            // `<T extends A & B>`
            '&' if !text[at + 1..].starts_with('&') && !text[..at].ends_with('&') => {}
            _ if is_word(ch) => {}
            _ => return None,
        }
        if depth == 0 {
            return None;
        }
    }
    None
}

/// The parts between the commas outside of brackets and strings.
fn items(text: &str) -> Option<Vec<&str>> {
    let bytes = text.as_bytes();
    let (mut parts, mut start, mut at) = (Vec::new(), 0, 0);
    while at < bytes.len() {
        at += match bytes[at] {
            b'"' | b'\'' => quoted(text, at)?,
            b'(' | b'[' | b'{' => brackets(&text[at..])?,
            b'<' => angle(&text[at..]).unwrap_or(1),
            b',' => {
                parts.push(text[start..at].trim());
                start = at + 1;
                1
            }
            _ => 1,
        };
    }
    parts.push(text[start..].trim());
    parts.retain(|part| !part.is_empty());
    Some(parts)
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
                at += quoted(text, at)?;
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

/// The length of the text whose first quote stands at a place, also of `@"C:\"` and `$"{a["b"]}"`
/// of C#, which can go over several lines.
fn quoted(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let before = |steps: usize| at.checked_sub(steps).map_or(0, |at| bytes[at]);
    if bytes[at] != b'"' || !matches!(before(1), b'@' | b'$') || text[at..].starts_with("\"\"\"\n")
    {
        return string(&text[at..]);
    }
    let whole = before(1) == b'@' || before(2) == b'@';
    let filled = before(1) == b'$' || before(2) == b'$';
    if !filled {
        return Some(verbatim(&text[at..]));
    }
    let mut end = at + 1;
    while end < bytes.len() {
        end += match bytes[end] {
            b'"' if whole && bytes.get(end + 1) == Some(&b'"') => 2,
            b'"' => return Some(end + 1 - at),
            b'\\' if !whole => 2,
            b'\n' if !whole => return None,
            b'{' if bytes.get(end + 1) == Some(&b'{') => 2,
            b'{' => brackets(&text[end..])?,
            _ => 1,
        };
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
            b'"' | b'\'' => quoted(inside, at)?,
            b'(' | b'[' | b'{' => brackets(&inside[at..])?,
            b'/' if bytes.get(at + 1) == Some(&b'/') => memchr::memchr(b'\n', &bytes[at..])?,
            _ => 1,
        };
    }
    None
}

/// The forms of the arguments up to the closing parenthesis.
fn arguments(text: &str, reader: Reader) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let mut forms = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' | b'\'' => {
                at += quoted(text, at)?;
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
                forms.push(reader.read(without_notes(&text[start..at])));
                start = at + 1;
            }
            b')' => {
                forms.push(reader.read(without_notes(&text[start..at])));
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

/// An argument without the comments in front of it and the one in brackets behind it.
fn without_notes(argument: &str) -> &str {
    let mut text = argument.trim();
    loop {
        let rest = if text.starts_with("//") {
            text.split_once('\n').map_or("", |(_, rest)| rest)
        } else if text.starts_with("/*") {
            text.split_once("*/").map_or("", |(_, rest)| rest)
        } else {
            break;
        };
        text = rest.trim_start();
    }
    if text.ends_with("*/")
        && let Some(note) = text.rfind("/*")
    {
        text = text[..note].trim_end();
    }
    text
}

/// Whether the word that ends the text is written like a type.
fn is_generic(text: &str) -> bool {
    last_word(text).starts_with(char::is_uppercase)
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
                at += quoted(text, at)?;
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

/// The operators of an expression outside of brackets and strings with their places; nothing for
/// text that was cut. `is`, `as` and `instanceof` count behind an operand, a sign in front of one
/// is part of it, as is `!` behind one.
fn operators(text: &str) -> Option<Vec<(usize, &'static str)>> {
    const SIGNS: [&str; 30] = [
        "->", "=>", "::", "??", "?.", "&&", "||", "==", "!=", "<=", ">=", "<<", ">>", "++", "--",
        "+", "-", "*", "/", "%", "&", "|", "^", "<", ">", "?", ":", "=", "!", "~",
    ];
    const WORDS: [&str; 5] = ["instanceof", "is", "as", "switch", "with"];
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut operand = false;
    let mut at = 0;
    while at < bytes.len() {
        let rest = &text[at..];
        match bytes[at] {
            b'"' | b'\'' => {
                at += quoted(text, at)?;
                operand = true;
                continue;
            }
            b'(' | b'[' | b'{' => {
                at += brackets(rest)?;
                operand = true;
                continue;
            }
            b'/' if rest.starts_with("//") => {
                at += memchr::memchr(b'\n', rest.as_bytes())?;
                continue;
            }
            b'/' if rest.starts_with("/*") => {
                at += rest.find("*/")? + 2;
                continue;
            }
            // `(a > 1, b)` is a tuple.
            b',' => return None,
            // `new Map<String, Row>()`, `rows.<Row>get()`
            b'<' if text[..at].ends_with('.')
                || last_word(text[..at].trim_end()).starts_with(char::is_alphabetic) =>
            {
                let length = angle(rest).filter(|&length| {
                    let next = rest[length..].trim_start();
                    is_generic(text[..at].trim_end())
                        || text[..at].ends_with('.')
                        || next.starts_with('(')
                });
                if let Some(length) = length {
                    at += length;
                    continue;
                }
            }
            _ => {}
        }
        let mut length = rest.find(|ch| !is_word(ch)).unwrap_or(rest.len());
        if length > 0 {
            // `1.5e-3`
            let number = rest.starts_with(|ch: char| ch.is_ascii_digit());
            if number
                && !rest.starts_with("0x")
                && !rest.starts_with("0X")
                && rest[..length].ends_with(['e', 'E'])
                && rest[length..].starts_with(['+', '-'])
            {
                length += 1;
            }
            let member = text[..at].trim_end().ends_with('.');
            let word = WORDS.iter().find(|word| **word == &rest[..length]);
            match word.filter(|_| operand && !member) {
                Some(word) => {
                    found.push((at, *word));
                    operand = false;
                }
                None => operand = !matches!(&rest[..length], "new" | "await" | "not"),
            }
            at += length;
            continue;
        }
        let Some(sign) = SIGNS.iter().find(|sign| rest.starts_with(**sign)) else {
            at += rest.chars().next()?.len_utf8();
            continue;
        };
        let part = match *sign {
            "++" | "--" => true,
            "+" | "-" | "~" | "&" | "*" => !operand,
            "!" => operand,
            _ => false,
        };
        if !part {
            found.push((at, *sign));
            operand = false;
        }
        at += sign.len();
    }
    Some(found)
}

/// The form that the operators of an argument give it; nothing for one without operators.
fn operation(text: &str, reader: Reader) -> Option<String> {
    let unknown = || Some("?".to_owned());
    let Some(signs) = operators(text) else {
        return unknown();
    };
    let &(first, sign) = signs.first()?;
    match sign {
        "->" | "=>" => {
            return Some(
                parameters_of(&text[..first])
                    .map_or("?".to_owned(), |parameters| format!("->{parameters}")),
            );
        }
        "::" => return Some("->".to_owned()),
        _ => {}
    }
    if let Some(question) = signs.iter().position(|(_, sign)| *sign == "?") {
        let mut open = 0_usize;
        for &(at, sign) in &signs[question + 1..] {
            match sign {
                "?" => open += 1,
                ":" if open == 0 => {
                    let left = reader.part(&text[signs[question].0 + 1..at]);
                    return Some(either(left, reader.part(&text[at + 1..])));
                }
                ":" => open -= 1,
                _ => {}
            }
        }
        return unknown();
    }
    if let Some(&(at, _)) = signs.iter().find(|(_, sign)| *sign == "??") {
        let mut left = reader.part(&text[..at]);
        // `count ?? 1` is never nothing, whatever `count` is.
        if left.starts_with('@') && !left.contains('|') {
            left.push_str("??");
        }
        let right = reader.part(&text[at + 2..]);
        // `row.Trace?.ToString() ?? ""`: only a text can be a text instead.
        if left == "?" && right == "=String" {
            return Some(right);
        }
        return Some(either(left, right));
    }
    let decides = |sign: &str| {
        matches!(
            sign,
            "&&" | "||" | "==" | "!=" | "<" | ">" | "<=" | ">=" | "!" | "is" | "instanceof"
        )
    };
    if signs.iter().any(|&(_, sign)| decides(sign)) {
        return Some("=boolean".to_owned());
    }
    if let Some(&(at, "as")) = signs.last() {
        let written = text[at + 2..].trim().trim_end_matches('?');
        let class = written.split('<').next().unwrap_or_default().trim_end();
        let plain = class.chars().all(|ch| is_word(ch) || ch == '.');
        return Some(if plain && !class.is_empty() {
            format!("={}", class.rsplit('.').next().unwrap_or(class))
        } else {
            "?".to_owned()
        });
    }
    let arithmetic = |sign: &str| matches!(sign, "+" | "-" | "*" | "/" | "%");
    if !signs.iter().all(|&(_, sign)| arithmetic(sign)) {
        return unknown();
    }
    let ends = signs.iter().map(|&(at, _)| at).chain([text.len()]);
    let mut start = 0;
    let mut parts: Vec<String> = Vec::with_capacity(signs.len() + 1);
    for end in ends {
        let part = reader.part(&text[start..end]);
        let plain = !part.contains(['|', '+', ':']) && part.starts_with(['=', '@']);
        parts.push(if plain { part } else { "?".to_owned() });
        start = end + 1;
    }
    // `rows + "x"` is a list in Kotlin and Scala, so only the first operand makes a string there.
    let joins = signs.iter().any(|(_, sign)| *sign == "+");
    let everywhere = matches!(reader.file_type, FileType::Java | FileType::CSharp);
    let is_text = |part: &String| part == "=String";
    if joins && (everywhere && parts.iter().any(is_text) || parts.first().is_some_and(is_text)) {
        return Some("=String".to_owned());
    }
    if parts.iter().all(|part| part.starts_with("=#")) {
        // Past the range of `int` the language decides whether the result wraps around.
        let small = folded(&signs, &parts).filter(|value| i32::try_from(*value).is_ok());
        return small.map(|value| format!("=#{value}")).or_else(unknown);
    }
    let open = parts.iter().any(|part| part == "?");
    if open && !parts.iter().any(|part| part.starts_with('@')) {
        return unknown();
    }
    Some(format!("+{}", parts.join("+")))
}

/// The value of an operation on numbers in the text.
fn folded(signs: &[(usize, &str)], parts: &[String]) -> Option<i128> {
    let mut values = parts
        .iter()
        .map(|part| part.strip_prefix("=#")?.parse::<i128>().ok());
    let (mut sum, mut product) = (0_i128, values.next()??);
    for ((_, sign), value) in signs.iter().zip(values) {
        let value = value?;
        match *sign {
            "*" => product = product.checked_mul(value)?,
            "/" => product = product.checked_div(value)?,
            "%" => product = product.checked_rem(value)?,
            _ => {
                sum = sum.checked_add(product)?;
                product = if *sign == "-" {
                    value.checked_neg()?
                } else {
                    value
                };
            }
        }
    }
    sum.checked_add(product)
}

/// The value of `-5`, `0xFF`, `0b1` and `1_000`.
fn whole_number(text: &str) -> Option<i128> {
    let digits = text.trim_start_matches(['-', '+', ' ']);
    let signs = text[..text.len() - digits.len()].matches('-').count();
    let digits = digits.replace('_', "").to_ascii_lowercase();
    let value = if let Some(hex) = digits.strip_prefix("0x") {
        i128::from_str_radix(hex, 16)
    } else if let Some(bits) = digits.strip_prefix("0b") {
        i128::from_str_radix(bits, 2)
    } else {
        digits.parse()
    };
    let value = value.ok()?;
    if signs % 2 == 1 {
        value.checked_neg()
    } else {
        Some(value)
    }
}

/// The type of a number in the text of C# or Kotlin that states none itself.
pub(crate) fn number_type(value: i128, csharp: bool) -> &'static str {
    if i32::try_from(value).is_ok() {
        "int"
    } else if csharp && u32::try_from(value).is_ok() {
        "uint"
    } else if !csharp || i64::try_from(value).is_ok() {
        "long"
    } else {
        "ulong"
    }
}

/// `=int` for a number of C# whose value does not count any more.
fn without_value(form: String) -> String {
    let value = form.strip_prefix("=#").and_then(|value| value.parse().ok());
    value.map_or(form, |value| format!("={}", number_type(value, true)))
}

/// The form of one of two values. `c ? 1 : 2` is no constant any more.
fn either(left: String, right: String) -> String {
    let (left, right) = (without_value(left), without_value(right));
    if left == right || right == "?" {
        right
    } else if left == "?" || left.contains(':') || right.contains(':') {
        "?".to_owned()
    } else {
        format!("{left}|{right}")
    }
}

/// The number of parameters in front of the arrow of a lambda.
fn parameters_of(head: &str) -> Option<usize> {
    let head = head.trim();
    let head = head.strip_prefix("static ").unwrap_or(head).trim_start();
    let head = head.strip_prefix("async ").unwrap_or(head).trim_start();
    if head.starts_with('(') && brackets(head) == Some(head.len()) {
        return items(&head[1..head.len() - 1]).map(|parameters| parameters.len());
    }
    (!head.is_empty() && head.chars().all(is_word)).then_some(1)
}

/// `row.cells().size()` of `row.cells(a, b).size()`, `rows[].size()` of `rows[i].size()`: names,
/// calls and elements joined by dots.
fn path(text: &str) -> Option<String> {
    let mut path = String::new();
    let mut rest = text;
    loop {
        // `rows.<Row>get(1)`
        if rest.starts_with('<') {
            rest = rest[angle(rest)?..].trim_start();
        }
        let end = rest.find(|ch| !is_word(ch)).unwrap_or(rest.len());
        if end == 0 || rest.starts_with(|ch: char| ch.is_ascii_digit()) {
            return None;
        }
        path.push_str(&rest[..end]);
        rest = rest[end..].trim_start();
        // `rows.Get<Row>(1)`
        if rest.starts_with('<') {
            rest = rest[angle(rest)?..].trim_start();
        }
        if rest.starts_with('(') {
            path.push_str("()");
            rest = rest[brackets(rest)?..].trim_start();
        }
        loop {
            if rest.starts_with('[') {
                path.push_str("[]");
                rest = rest[brackets(rest)?..].trim_start();
            } else if let Some(behind) = rest.strip_prefix('!') {
                rest = behind.trim_start();
            } else {
                break;
            }
        }
        if rest.is_empty() {
            return Some(path);
        }
        rest = rest.strip_prefix('.')?.trim_start();
        path.push('.');
    }
}

/// The form of the steps behind a value: `@Row.name()` for `=Row` and `.name()`.
fn steps(value: &str, behind: &str) -> String {
    let Some(steps) = behind
        .strip_prefix('.')
        .and_then(|steps| path(steps.trim_start()))
    else {
        return "?".to_owned();
    };
    if value.contains(['|', '[', ':']) {
        return "?".to_owned();
    }
    match (value.strip_prefix('='), value.strip_prefix('@')) {
        (Some(from), _) | (_, Some(from)) => format!("@{from}.{steps}"),
        _ => "?".to_owned(),
    }
}

/// The form of an expression of Kotlin.
pub(crate) fn kotlin_form(argument: &str) -> String {
    Reader::new(FileType::Kotlin).read(argument)
}

/// The form of the receiver of a call in C#.
pub(crate) fn csharp_receiver(receiver: &str) -> String {
    Reader::new(FileType::CSharp).read(receiver)
}

/// The forms that Kotlin, Scala and Groovy write differently, in the words of [`form`].
fn other_form(argument: &str, reader: Reader) -> String {
    let text = argument.trim().trim_end_matches("!!").trim_end();
    let first = &text[..text.find(|ch| !is_word(ch)).unwrap_or(text.len())];
    let rest = text[first.len()..].trim_start();
    let known = |name: &str| format!("={name}");
    // `name = value`, and `name: value` of Groovy, which fills a map.
    if let Some(value) = rest.strip_prefix('=')
        && !first.is_empty()
        && !value.starts_with(['=', '>'])
    {
        let value = reader.part(value);
        // A name in a value is an assignment.
        return if value.contains(':') {
            "?".to_owned()
        } else {
            format!("{first}:{value}")
        };
    }
    if rest.starts_with(':') && !rest.starts_with("::")
        || matches!(
            first,
            "if" | "when" | "try" | "object" | "return" | "throw" | "match" | "await"
        )
    {
        return "?".to_owned();
    }
    // `row => row.id`; neither `a <=> b` nor `rows.map(row => 1)` is a lambda.
    let lambda = text.contains("=>")
        && operators(text)
            .is_some_and(|signs| signs.first().is_some_and(|&(_, sign)| sign == "=>"));
    if text.starts_with('{') || first == "fun" || lambda {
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
    let found = form(text, reader);
    // In Groovy `'x'` is a string, `a / b` a decimal number and `a <=> b` no condition.
    if found.contains("=char")
        || found.contains('+') && text.contains('/')
        || found == "=boolean" && text.contains("<=>")
    {
        return "?".to_owned();
    }
    found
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
fn csharp_form(argument: &str, reader: Reader) -> String {
    let text = argument.trim();
    let first = &text[..text.find(|ch| !is_word(ch)).unwrap_or(text.len())];
    let rest = text[first.len()..].trim_start();
    let known = |name: &str| format!("={name}");
    // `name: value` picks a parameter, `out row` passes no value.
    if !first.is_empty() && rest.starts_with(':') && !rest.starts_with("::") {
        let value = reader.part(&rest[1..]);
        return if value.contains(':') {
            "?".to_owned()
        } else {
            format!("{first}:{value}")
        };
    }
    // Only a parameter with the same word takes these.
    if matches!(first, "out" | "ref") {
        return format!("?{first}");
    }
    if matches!(first, "in" | "await" | "from") {
        return "?".to_owned();
    }
    if first == "delegate" {
        return "->".to_owned();
    }
    // `global::App.Row.One`
    if first == "global"
        && let Some(rest) = rest.strip_prefix("::")
    {
        return reader.part(rest);
    }
    if first == "default" && rest.starts_with('(') && brackets(rest) == Some(rest.len()) {
        let name = rest[1..rest.len() - 1].trim();
        let plain = name
            .chars()
            .all(|ch| is_word(ch) || matches!(ch, '.' | '?'));
        if is_delegate(name) {
            // A comma separates the forms.
            let name = name
                .trim_end_matches('?')
                .replace(',', "&")
                .replace(' ', "");
            return known(&name);
        }
        return if plain {
            csharp_known(name)
        } else {
            "?".to_owned()
        };
    }
    if let Some(form) = operation(text, reader) {
        return match form.strip_prefix('=') {
            Some(name) if !name.contains('|') => csharp_known(name),
            _ => form,
        };
    }
    let text = text.trim_end_matches('!').trim_end();
    if ["$\"", "@\"", "$@\"", "@$\""]
        .iter()
        .any(|mark| text.starts_with(mark))
    {
        return known("String");
    }
    if first == "nameof" && rest.starts_with('(') && brackets(rest) == Some(rest.len()) {
        return known("String");
    }
    if first == "typeof" && rest.starts_with('(') && brackets(rest) == Some(rest.len()) {
        return known("Type");
    }
    // `"a,b"u8` and `"a,b"u8.ToArray()`
    if text.starts_with('"')
        && let Some(end) = quoted(text, 0)
        && let Some(rest) = text[end..].strip_prefix("u8")
    {
        return match rest.trim() {
            "" => known("ReadOnlySpan"),
            ".ToArray()" => known("byte[]"),
            _ => "?".to_owned(),
        };
    }
    // `typeof(Row).FullName!`
    if first == "typeof"
        && let Some(end) = brackets(rest)
        && matches!(
            rest[end..].trim_end_matches('!'),
            ".AssemblyQualifiedName" | ".FullName" | ".Name" | ".Namespace"
        )
    {
        return known("String");
    }
    if first == "new" && !rest.starts_with(is_word) {
        // `new { Name = "a" }` has a type without a name, `new[] { 1, 2 }` that of its elements.
        if rest.starts_with('{') && brackets(rest) == Some(rest.len()) {
            return known("new");
        }
        let element = rest
            .strip_prefix("[]")
            .map(str::trim)
            .filter(|list| list.starts_with('{') && brackets(list) == Some(list.len()))
            .and_then(|list| items(&list[1..list.len() - 1]))
            .map(|list| {
                list.first()
                    .map_or("?".to_owned(), |first| without_value(reader.part(first)))
            });
        return element.map_or("?".to_owned(), |element| {
            match element
                .strip_prefix('=')
                .filter(|name| !name.contains(['[', '|']))
            {
                Some(name) => format!("={name}[]"),
                None => "=?[]".to_owned(),
            }
        });
    }
    if first == "new"
        && let Some(open) = text.find('{')
        && !text[..open].contains('(')
        && !text[..open].trim_end().ends_with(']')
    {
        // `new Row { Name = "a" }`, but not `new Row[] { a }`
        return primary(&format!("{}()", text[..open].trim_end()), reader);
    }
    let number = text.trim_start_matches(['-', '+', ' ']);
    let digits = number.trim_end_matches(['u', 'U', 'l', 'L']);
    let suffix = &number[digits.len()..];
    if digits.starts_with(|ch: char| ch.is_ascii_digit())
        && suffix.len() == 2
        && suffix.contains(['u', 'U'])
    {
        return known("ulong");
    }
    if number.starts_with(|ch: char| ch.is_ascii_digit()) && text.ends_with(['m', 'M', 'u', 'U']) {
        return known(if text.ends_with(['m', 'M']) {
            "decimal"
        } else {
            "uint"
        });
    }
    let form = primary(text, reader);
    match form.strip_prefix('=') {
        Some("Class") => known("Type"),
        Some(name) => csharp_known(name),
        None if form.ends_with(".GetType()") || form == "@GetType()" => known("Type"),
        None if form.ends_with("ToString()") => known("String"),
        None => form,
    }
}

/// The keywords of C# for types in the words that Java and C# share here.
pub(crate) fn csharp_type(name: &str) -> &str {
    match name {
        "string" => "String",
        "object" | "dynamic" => "Object",
        "bool" | "Boolean" => "boolean",
        "SByte" => "sbyte",
        "Byte" => "byte",
        "Int16" => "short",
        "UInt16" => "ushort",
        "Int32" => "int",
        "UInt32" => "uint",
        "Int64" => "long",
        "UInt64" => "ulong",
        "Single" => "float",
        "Double" => "double",
        "Decimal" => "decimal",
        "Char" => "char",
        _ => name,
    }
}

/// Whether a type is a function of .NET, whose type arguments tell overloads apart.
pub(crate) fn is_delegate(name: &str) -> bool {
    let head = name.split('<').next().unwrap_or(name).trim_end();
    matches!(head, "Action" | "Func" | "Predicate")
}

/// The form of a type of C#: `=Object[]` of `object[]`.
fn csharp_known(name: &str) -> String {
    if let Some(plain) = name.strip_suffix('?') {
        return csharp_known(plain) + "?";
    }
    let plain = name.trim_end_matches("[]");
    format!("={}{}", csharp_type(plain), &name[plain.len()..])
}

fn form(argument: &str, reader: Reader) -> String {
    let text = argument.trim();
    operation(text, reader).unwrap_or_else(|| primary(text, reader))
}

/// The form of an argument without operators.
fn primary(text: &str, reader: Reader) -> String {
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
    if text.starts_with(['"', '\'']) {
        let Some(end) = string(text) else {
            return unknown();
        };
        let rest = text[end..].trim_start();
        // `"a".length()` goes on from the string.
        let literal = known(if text.starts_with('"') {
            "String"
        } else {
            "char"
        });
        return if rest.is_empty() {
            literal
        } else {
            steps(&literal, rest)
        };
    }
    let digits = text.trim_start_matches(['-', '+', '~', ' ']);
    if digits.starts_with(|ch: char| ch.is_ascii_digit()) {
        let hex = digits.starts_with("0x") || digits.starts_with("0X");
        // `2.5e-38`
        let exponent = |at: usize| !hex && digits[..at].ends_with(['e', 'E']);
        if !digits.char_indices().all(|(at, ch)| {
            ch.is_alphanumeric()
                || matches!(ch, '.' | '_')
                || matches!(ch, '+' | '-') && exponent(at)
        }) {
            return unknown();
        }
        // C# and Kotlin give a constant the type that is asked for, if its value fits.
        let constant = matches!(reader.file_type, FileType::CSharp | FileType::Kotlin);
        if let Some(value) = constant.then(|| whole_number(text)).flatten() {
            return known(&format!("#{value}"));
        }
        return known(match digits.chars().next_back() {
            Some('u' | 'U') if !hex => return unknown(),
            Some('l' | 'L') => "long",
            Some('f' | 'F') if !hex => "float",
            Some('d' | 'D') if !hex => "double",
            _ if !hex && digits.contains(['.', 'e', 'E']) => "double",
            _ => "int",
        });
    }
    if digits.len() < text.len() {
        // `-count` is a number, `++count` what it was.
        let value = reader.part(digits);
        return match value.strip_prefix(['=', '@']) {
            Some(_) if !value.contains(['|', '+']) => format!("+{value}"),
            _ => unknown(),
        };
    }
    // `(Class) Row.class` states another type.
    if let Some(name) = text.strip_suffix(".class")
        && !text.starts_with('(')
    {
        return if is_path(name.trim_end_matches("[]")) {
            known(&format!("Class<{name}>"))
        } else {
            unknown()
        };
    }
    // `rows.toArray(new Row[0])` gives what it is handed.
    if reader.file_type == FileType::Java
        && let Some((_, made)) = text.rsplit_once(".toArray(new ")
        && let Some((name, size)) = made.split_once('[')
        && is_path(name)
        && size
            .strip_suffix("])")
            .is_some_and(|size| !size.contains(['[', '{']))
    {
        return known(&format!("{}[]", name.rsplit('.').next().unwrap_or(name)));
    }
    if let Some(rest) = text.strip_prefix("new ") {
        let mut rest = rest.trim_start();
        // `new @Mark Row()`
        while let Some(mark) = rest.strip_prefix('@') {
            let end = mark
                .find(|ch: char| !(is_word(ch) || ch == '.'))
                .unwrap_or(mark.len());
            rest = mark[end..].trim_start();
            if rest.starts_with('(') {
                rest = brackets(rest).map_or("", |length| rest[length..].trim_start());
            }
        }
        let end = rest
            .find(|ch: char| !(is_word(ch) || ch == '.'))
            .unwrap_or(rest.len());
        let name = rest[..end].rsplit('.').next().unwrap_or_default();
        let mut behind = rest[end..].trim_start();
        if behind.starts_with('<') {
            behind = group(behind).map_or("", |length| behind[length..].trim_start());
        }
        if behind.starts_with('[') {
            // `new int[2][]`, `new int[] { 1 }`; `new int[2, 3]` is no array of arrays.
            let mut pairs = String::new();
            while let Some(end) = behind.starts_with('[').then(|| brackets(behind)).flatten() {
                if behind[..end].contains(',') {
                    return unknown();
                }
                pairs.push_str("[]");
                behind = behind[end..].trim_start();
            }
            let alone = behind.is_empty()
                || behind.starts_with('{') && brackets(behind) == Some(behind.len());
            return if alone && !name.is_empty() {
                known(&format!("{name}{pairs}"))
            } else {
                unknown()
            };
        }
        if !behind.starts_with('(') || name.is_empty() {
            return unknown();
        }
        // `new A(...)` alone or with a body; `new Row(1).cells()` goes on from the class.
        let mut behind = brackets(behind).map_or("?", |length| behind[length..].trim_start());
        if behind.starts_with('{') {
            behind = brackets(behind).map_or("?", |length| behind[length..].trim_start());
        }
        return if behind.is_empty() {
            known(name)
        } else {
            steps(&known(name), behind)
        };
    }
    // `[first, second]` of C# becomes whatever list is asked for.
    if reader.file_type == FileType::CSharp
        && text.starts_with('[')
        && brackets(text) == Some(text.len())
    {
        return "[]".to_owned();
    }
    if text.starts_with('(')
        && let Some(end) = brackets(text)
    {
        let inner = text[1..end - 1].trim();
        let value = text[end..].trim_start();
        // `(row)`, `((Row) value).cells()`
        if value.is_empty() {
            return reader.part(inner);
        }
        if value.starts_with('.') {
            return steps(&reader.part(inner), value);
        }
        // `(Type) value`, `(Type?)value`
        let plain = inner.split('<').next().unwrap_or_default().trim_end();
        let plain = plain.trim_end_matches('?');
        let name = plain.trim_end_matches("[]");
        let array = &plain[name.len()..];
        let name = name.trim_end_matches('?');
        let cast = is_path(name)
            && value.starts_with(|ch: char| is_word(ch) || matches!(ch, '(' | '"' | '\'' | '@'));
        return if cast {
            // `(int?)null` of C# can be nothing.
            let optional = reader.file_type == FileType::CSharp && inner.ends_with('?');
            let mark = if optional && array.is_empty() {
                "?"
            } else {
                ""
            };
            known(&format!(
                "{}{array}{mark}",
                name.rsplit('.').next().unwrap_or(name)
            ))
        } else {
            unknown()
        };
    }
    let Some(path) = path(text) else {
        return unknown();
    };
    if path.ends_with("toString()") {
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
    use crate::domain::facts::SymKind;

    const LANGUAGES: [FileType; 5] = [
        FileType::Java,
        FileType::CSharp,
        FileType::Kotlin,
        FileType::Scala,
        FileType::Groovy,
    ];

    #[test]
    fn csharp_arguments_tell_their_type() {
        for (call, expected) in [
            (
                "f(typeof(Row), nameof(a.B), a.GetType())",
                "=Type,=String,=Type",
            ),
            (
                "f(x => x.Go(), async (a, b) => { }, delegate { })",
                "->1,->2,->",
            ),
            (
                "f($\"{a}\", 1.5m, true, (string)a)",
                "=String,=decimal,=boolean,=String",
            ),
            (
                "f(new Row { Name = 1 }, new Row<A>(1), new(), new[] { 1 })",
                "=Row,=Row,?,=int[]",
            ),
            (
                "f(name: 1, out var a, ref b, await c)",
                "name:=#1,?out,?ref,?",
            ),
            (
                "f(a as b.Row<C>, a ?? b, !a, a.b)",
                "=Row,@a??|@b,=boolean,@a.b",
            ),
            (
                "f(new Row(a => a.b = 1), \"is it? no!\", new { A = 1 }, (Row?)null, b!)",
                "=Row,=String,=new,=Row?,@b",
            ),
            (
                "f((object?[]?)null, a is Row b, a.Get<B>(c), (string s, int i) => 1)",
                "=Object[],=boolean,@a.Get(),->2",
            ),
            (
                "f(new object[] { a }, new string[2], new bool[1][])",
                "=Object[],=String[],=boolean[][]",
            ),
            (
                "f(-5, 0xFF, 5_000_000_000, 2 + 3 * 4, c ? 1 : 2, 0xFFu, 99999 * 99999)",
                "=#-5,=#255,=#5000000000,=#14,=int,=uint,?",
            ),
        ] {
            let forms = opening(call, "f")
                .and_then(|text| arguments(text, Reader::new(FileType::CSharp)))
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
                "=String,name:=String,rows:=List,->,=#5",
            ),
            ("f(a as Row<B>, a ?: b, a?.c, *d, a!!)", "=Row,?,?,?,@a"),
            (
                "f(Row(1), a == b, x = y == z)",
                "@Row(),=boolean,x:=boolean",
            ),
            (
                "f(classOf[Row], x => x + 1, s\"$a\", a = 1)",
                "=Class,->,=String,a:=#1",
            ),
            (
                "f(n + 'x', n + 'xy', c ? 'ab' : 'cd', n + \"x\", n / 2, n - 2, a <=> b)",
                "?,+@n+=String,=String,+@n+=String,?,+@n+=#2,?",
            ),
            (
                "f(\"k => v\", a.map(x => y), (x, y) => z, a >= b)",
                "?,@a.map(),->,=boolean",
            ),
        ] {
            let forms = opening(call, "f")
                .and_then(|text| arguments(text, Reader::new(FileType::Kotlin)))
                .unwrap_or_default();
            assert_eq!(forms.join(","), expected, "{call}");
        }
        let call = "f(a = \"x\", B::class.c(), { d -> e }, listOf<F>(1), g as H?)";
        for end in 0..call.len() {
            let _ = opening(&call[..end], "f")
                .and_then(|text| arguments(text, Reader::new(FileType::Kotlin)));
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
                "=Class<String>,=Class<int[]>,null,=boolean",
            ),
            (
                "f(new Row(1, 2), new Map<String, Row>() { int a; }, new int[] {1, 2})",
                "=Row,=Map,=int[]",
            ),
            (
                "f(new Row(1).name(), a.b(c, d).e, x < y, a > b)",
                "@Row.name(),@a.b().e,=boolean,=boolean",
            ),
            (
                "f((Class<T>) t, (a) + b, (List<A>) null)",
                "=Class,+@a+@b,=List",
            ),
            (
                "f(x -> g(x), (a, b) -> a, Row::new, a.map(b -> c))",
                "->1,->2,->,@a.map()",
            ),
            (
                "f(name, this.row, this, \"a\".length())",
                "@name,@this.row,@this,@String.length()",
            ),
            (
                "f(a ? null : b.c(), a == null ? \"x\" : \"y\", a < b && c > d, !a)",
                "null|@b.c(),=String,=boolean,=boolean",
            ),
            (
                "f(2.5E-38f, '\"' + a + '\"', a.b + 6, -a, 1 - 2)",
                "=float,+=char+@a+=char,+@a.b+=int,+@a,+=int+=int",
            ),
            (
                "f(new Row<A>() { int b; }.kind(), ((a.Row) b).kind(), new @Mark Row())",
                "@Row.kind(),@Row.kind(),=Row",
            ),
            ("f(a[i], a.b[i][j].c(), (a) b)", "@a[],@a.b[][].c(),=a"),
            ("f(a /* , */, // b )\n c)", "@a,@c"),
            (
                "f(a + \"x\", g(b).toString(), row.getClass(), Long.MIN_VALUE)",
                "=String,=String,=Class,=long",
            ),
            ("f(\"\"\"\n a, b\n \"\"\")", "=String"),
        ] {
            let forms = opening(call, "f")
                .and_then(|text| arguments(text, Reader::new(FileType::Java)))
                .unwrap_or_default();
            assert_eq!(forms.join(","), expected, "{call}");
        }
        assert_eq!(opening("a.of(x).f <T> (y)", "f"), Some("y)"));
        let call = "f(new A<B>(\"x\", '\\'') { }, (C) d, e -> { g(); })";
        for end in 0..call.len() {
            let _ = opening(&call[..end], "f")
                .and_then(|text| arguments(text, Reader::new(FileType::CSharp)));
        }
    }

    #[test]
    fn a_name_is_an_array_where_its_last_declaration_says_so() {
        let source = "class A { int[] a; Row[][] b; String c[]; Map<A, B<C>>[] e; void f(List a, Row... d) {} }";
        let (outer, inner) = (source.len(), source.find("void").unwrap_or_default());
        let symbol = |parent, kind| Symbol {
            kind: Some(kind),
            parent,
            ..Symbol::default()
        };
        let symbols = [
            symbol(None, SymKind::Class),
            symbol(Some(0), SymKind::Method),
        ];
        let bindings = [Binding {
            scope: Some(1),
            name: "a".into(),
            type_name: "List".into(),
            line: 1,
            visibility: None,
            value_byte: u32::try_from(source.find("List").unwrap_or_default()).unwrap_or(NO_BYTE),
            declared: true,
        }];
        let spans = vec![(0, outer), (inner, outer - 2)];
        let arrays = Arrays::read(
            source,
            FileType::Java,
            &Texts::read(source),
            &spans,
            &symbols,
            &bindings,
        );
        let end = u32::try_from(outer).unwrap_or(NO_BYTE);
        for (scope, form, expected) in [
            (0, "@a", "=int[]"),
            (1, "@a", "@a"),
            // No array here: its declaration tells whether it is a list.
            (1, "@a[]", "@a[]"),
            (0, "@a[]", "=int"),
            (1, "@b[]", "?"),
            (1, "@b[][].c()", "@b.c()"),
            (1, "@c", "=String[]"),
            (1, "x:@d", "x:=Row[]"),
            (1, "@d.length", "=int"),
            (1, "null|@d[]", "null|=Row"),
            (1, "+@c.length+@g", "+=int+@g"),
            (1, "@e", "=Map[]"),
        ] {
            let settled = arrays.settle(&symbols, Some(scope), end, form);
            assert_eq!(settled, expected, "{scope} {form}");
        }
    }

    #[test]
    fn handlers_and_tests_declare_names() {
        for (file_type, code, expected) in [
            (
                FileType::Java,
                "void f() { try { } catch (final a.Row<B> r) { r.go(); } }",
                Some(("r", "a.Row")),
            ),
            (
                FileType::Java,
                "void f() { try { } catch (Row | Cell r) { } }",
                Some(("r", facts::PATTERN_BINDING)),
            ),
            (
                FileType::Java,
                "void f() { if (a instanceof Row r && r.b()) { } }",
                Some(("r", "Row")),
            ),
            (
                FileType::Java,
                "boolean f() { return a instanceof Row && b; }",
                None,
            ),
            (
                FileType::Java,
                "void f() { switch (a) { case ROW: b(); } }",
                None,
            ),
            (
                FileType::CSharp,
                "int F() => a switch { Row r => r.B, null => 0 };",
                Some(("r", "Row")),
            ),
            (
                FileType::CSharp,
                "void F() { if (a is not Row { B: 1 } r) return; }",
                Some(("r", "Row")),
            ),
            (FileType::CSharp, "void F() { G(a, async b => c); }", None),
            (
                FileType::CSharp,
                "bool F() { return a is Row or Cell; }",
                None,
            ),
            (FileType::CSharp, "bool F() => \u{e9} x => 1;", None),
        ] {
            let mut facts = Facts::default();
            add_names(file_type, code, &Texts::read(code), &Vec::new(), &mut facts);
            let found = facts.bindings.first();
            let found =
                found.map(|binding| (binding.name.to_string(), binding.type_name.to_string()));
            let expected = expected.map(|(name, class)| (name.to_owned(), class.to_owned()));
            assert_eq!(found, expected, "{code}");
            for (end, _) in code.char_indices() {
                for cut in [&code[..end], &code[end..]] {
                    let texts = Texts::read(cut);
                    add_names(file_type, cut, &texts, &Vec::new(), &mut Facts::default());
                }
            }
        }
    }

    /// Letters of several bytes at every place where an operator, a bracket or a cut can stand.
    #[test]
    fn any_text_has_a_form() {
        let code = "é.ü<ß>(new @ö Ä<Ö>[]{'é', \"\\é\"}, (é?[]) ü[é].ö()!, é ? -ü : ö + 1e-é, é is Ä ä => ü, \
                    é: ö as É, ä /* é */ < ö && !é, @\"é\", $\"é\", é ?? ü, é -> ö, é::ü, <é, é>, … \u{3000}é)";
        let declared = format!(
            "catch (final Ä<É> é) {{ {code} }} a instanceof É[] é; case É é: é is É {{ é }} ü"
        );
        for source in [code, declared.as_str()] {
            for (cut, _) in source.char_indices() {
                for text in [&source[..cut], &source[cut..]] {
                    for name in ["é", "ü", "ö"] {
                        let _ = next_call(text, name);
                        let _ = type_arguments(text, name);
                        for file_type in LANGUAGES {
                            let reader = Reader::new(file_type);
                            let _ = opening(text, name).and_then(|text| arguments(text, reader));
                        }
                    }
                    for file_type in LANGUAGES {
                        let _ = Reader::new(file_type).read(text);
                    }
                    let _ = (
                        statement(text, 0),
                        leaves(text, 0),
                        blank(text),
                        verbatim(text),
                    );
                    let texts = Texts::read(text);
                    for file_type in [FileType::Java, FileType::CSharp] {
                        let mut facts = Facts::default();
                        add_names(file_type, text, &texts, &Vec::new(), &mut facts);
                        add_conversions(text, &texts, &Vec::new(), &mut facts);
                        let bindings = &facts.bindings;
                        let arrays =
                            Arrays::read(text, file_type, &texts, &Vec::new(), &[], bindings);
                        let _ = arrays.settle(&[], None, 0, "@é[].ü");
                    }
                }
            }
        }
    }

    /// Thousands of brackets, conditions or operands end with nothing known, in short time.
    #[test]
    fn deep_arguments_end() {
        const MANY: usize = 5_000;
        for file_type in LANGUAGES {
            let reader = Reader::new(file_type);
            for text in [
                format!("{}b{}", "(".repeat(MANY), ")".repeat(MANY)),
                format!("{}1", "b == 1 ? 1 : ".repeat(MANY)),
                format!("{}b", "a ?? ".repeat(MANY)),
                format!("{}b", "a:".repeat(MANY)),
                format!("{}b", "a = ".repeat(MANY)),
                format!("{}b", "a < ".repeat(MANY)),
                format!("{}b", "- ".repeat(MANY)),
                "global::".repeat(MANY),
                format!("a{}", "[0]".repeat(MANY)),
                format!("new int{}", "[1]".repeat(MANY)),
            ] {
                let _ = reader.read(&text);
            }
        }
        let nested = "if (a) ".repeat(MANY);
        assert!(statement(&nested, 0) <= nested.len());
        let reader = Reader::new(FileType::Java);
        assert_eq!(reader.read("(((b)))"), "@b");
        assert_eq!(Reader::new(FileType::CSharp).read("(a > 1, b)"), "?");
    }

    /// A pattern variable is seen under its test, behind it only where a failed test leaves.
    #[test]
    fn a_tested_name_ends_with_its_statement() {
        for (code, expected) in [
            ("{ if (o instanceof Row r) { a(r); } b(r); }", "a"),
            (
                "{ if (o instanceof Row r && a(r)) b(r); else c(r); d(r); }",
                "ab",
            ),
            ("{ if (!(o instanceof Row r)) return; a(r); }", "a"),
            (
                "{ if (!(o instanceof Row r)) { log(); throw x; } a(r); }",
                "a",
            ),
            (
                "{ if (!(o instanceof Row r)) { a(r); } else { b(r); } c(r); }",
                "b",
            ),
            ("{ while (o instanceof Row r) a(r); b(r); }", "a"),
            ("{ boolean x = o instanceof Row r && a(r); b(r); }", "a"),
            ("{ use(o instanceof Row r ? a(r) : 1); b(r); }", "a"),
        ] {
            let mut facts = Facts::default();
            let texts = Texts::read(code);
            add_names(FileType::Java, code, &texts, &Vec::new(), &mut facts);
            let seen: String = ["a", "b", "c", "d"]
                .into_iter()
                .filter(|name| {
                    let place = code.find(&format!("{name}(r)")).unwrap_or(code.len());
                    let place = u32::try_from(place).unwrap_or(NO_BYTE);
                    let mut ranges = facts.bindings.iter().filter_map(|it| it.visibility.clone());
                    ranges.any(|range| range.contains(&place))
                })
                .collect();
            assert_eq!(seen, expected, "{code}");
        }
    }

    #[test]
    fn texts_and_comments_declare_nothing() {
        let code = r#"Log("this is Cell row"); /* a is Cell row */ // a is Cell row
            Log(@"C:\"); Log(@"a "" is Cell row"); if (a is Row r) { }"#;
        let mut facts = Facts::default();
        let texts = Texts::read(code);
        add_names(FileType::CSharp, code, &texts, &Vec::new(), &mut facts);
        let names: Vec<&str> = facts.bindings.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["r"]);
    }
}
