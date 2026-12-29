//! Jinja templates: tags are cut as Jinja cuts them (comments, `raw`, `-` and `+` marks), their
//! expressions read by a small lexer. Blocks, macros and top-level `set` names become symbols;
//! names that Jinja looks up in other templates, in Python or in Ansible variables become
//! references of their own form (`facts::JINJA_NAME`), resolved in `src/resolve/jinja.rs`. What
//! Python states for templates is read by `src/extract/jinja_python.rs`.

use crate::domain::facts::{
    Facts, JINJA_NAME, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind,
    SymKind, Symbol,
};
use crate::domain::hash::FastMap;

/// Names that Jinja itself gives every template.
const GIVEN: [&str; 26] = [
    "and",
    "caller",
    "cycler",
    "dict",
    "else",
    "false",
    "False",
    "if",
    "in",
    "is",
    "joiner",
    "kwargs",
    "lipsum",
    "loop",
    "namespace",
    "none",
    "None",
    "not",
    "or",
    "range",
    "self",
    "super",
    "true",
    "True",
    "varargs",
    "_",
];

/// Blocks inside of each other that own what they hold.
const DEEPEST: usize = 32;

/// A word, string or mark of an expression.
#[derive(Clone, Copy)]
pub(super) struct Word<'t> {
    pub(super) text: &'t str,
    pub(super) line: u32,
}

/// An open `{% block %}`, `{% for %}` and so on.
struct Open<'t> {
    tag: &'t str,
    symbol: Option<u32>,
    /// The innermost block or macro here.
    scope: Option<u32>,
    /// How many of the bound names were known before it.
    bound: usize,
}

/// What a name of an import stands for: the templates and, for `from`, the name there.
struct Import<'t> {
    templates: Vec<&'t str>,
    name: Option<&'t str>,
}

#[derive(Default)]
struct Reader<'t> {
    facts: Facts,
    open: Vec<Open<'t>>,
    /// Names that something in the template gives a meaning, the latest last, with the import that
    /// it is.
    bound: Vec<(&'t str, Option<usize>)>,
    /// Places of a name in `bound`.
    places: FastMap<&'t str, Vec<usize>>,
    imports: Vec<Import<'t>>,
    /// What other templates have to know: `extends`, `include`, `import`, separated by tabs.
    stated: Vec<String>,
    /// Every name that is read, not only those that are called.
    values: bool,
}

/// Whether a text is a template of Jinja or of one of the languages with the same tags.
pub(super) fn is_template(path: &str, text: &str) -> bool {
    (path.starts_with("templates/") || path.contains("/templates/"))
        && ["{%", "{{"]
            .iter()
            .any(|tag| memchr::memmem::find(text.as_bytes(), tag.as_bytes()).is_some())
}

/// The page around the tags of a template, for the reader of its scripts: a shown value
/// stands as a word, statements and comments are blank.
pub(super) fn page(text: &str) -> String {
    let mut page = text.as_bytes().to_vec();
    let mut at = 0;
    // Marks that nothing closes behind a place.
    let mut open = [false; 3];
    while let Some(next) = memchr::memchr(b'{', &page[at..]) {
        let start = at + next;
        let (mark, close, mut fill) = match page.get(start + 1) {
            Some(b'{') => (0, &b"}}"[..], b'_'),
            Some(b'%') => (1, &b"%}"[..], b' '),
            Some(b'#') => (2, &b"#}"[..], b' '),
            _ => {
                at = start + 1;
                continue;
            }
        };
        let end = (!open[mark])
            .then(|| memchr::memmem::find(&page[start + 2..], close))
            .flatten();
        let Some(end) = end else {
            open[mark] = true;
            at = start + 2;
            continue;
        };
        at = start + end + 4;
        for byte in &mut page[start..at] {
            if matches!(byte, b'\n' | b'\r') {
                // A word on two lines would be two.
                fill = b' ';
            } else {
                *byte = fill;
            }
        }
    }
    String::from_utf8(page).unwrap_or_default()
}

/// The words of an expression that stands alone, as in a value of YAML.
pub(super) fn expression_words(text: &str, line: u32) -> Vec<Word<'_>> {
    words(text, 0, line, "}}").0
}

/// Hands the words of every tag over, with whether it is a statement. Comments and what `raw`
/// holds are no tags.
pub(super) fn each_tag<'t>(text: &'t str, mut emit: impl FnMut(&[Word<'t>], bool)) {
    let bytes = text.as_bytes();
    let (mut at, mut line, mut counted) = (0, 1_u32, 0);
    while let Some(next) = memchr::memchr(b'{', &bytes[at..]) {
        at += next;
        line += memchr::memchr_iter(b'\n', &bytes[counted..at]).count() as u32;
        counted = at;
        let close = match bytes.get(at + 1) {
            Some(b'#') => {
                at = memchr::memmem::find(&bytes[at..], b"#}")
                    .map_or(bytes.len(), |end| at + end + 2);
                continue;
            }
            Some(b'%') => "%}",
            Some(b'{') => "}}",
            _ => {
                at += 1;
                continue;
            }
        };
        let (words, end) = words(text, at + 2, line, close);
        // `verbatim` and `comment` are those of Django.
        let skipped = words
            .iter()
            .map(|word| word.text)
            .find(|word| !matches!(*word, "-" | "+"));
        if close == "%}"
            && let Some(tag @ ("raw" | "verbatim" | "comment")) = skipped
        {
            at = end_of(text, end, &format!("end{tag}"));
            continue;
        }
        emit(&words, close == "%}");
        at = end;
    }
}

/// Adds the facts of a template; `values` asks for the variables that it reads, too.
pub(super) fn add(text: &str, values: bool, facts: &mut Facts) {
    let mut reader = Reader {
        values,
        ..Reader::default()
    };
    each_tag(text, |words, statement| {
        if statement {
            reader.statement(words);
        } else {
            reader.expression(words);
        }
    });
    let last = super::count_lines(text.as_bytes());
    let first = facts.symbols.len() as u32;
    for mut symbol in reader.facts.symbols {
        symbol.end_line = symbol.end_line.min(last.max(symbol.line));
        symbol.parent = symbol.parent.map(|parent| first + parent);
        facts.symbols.push(symbol);
    }
    let mut seen = crate::domain::hash::FastSet::default();
    for mut reference in reader.facts.refs {
        reference.scope = reference.scope.map(|scope| first + scope);
        let known = (
            reference.kind,
            reference.name.to_string(),
            reference.qualifier.as_deref().map(str::to_owned),
            reference.scope,
        );
        // A variable that is read again says nothing new.
        let again = !seen.insert(known);
        if !again || reference.kind != RefKind::Value {
            facts.refs.push(reference);
        }
    }
    store(facts, reader.stated);
}

/// Stores what other files have to know as one fact of the file.
pub(super) fn store(facts: &mut Facts, mut lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    lines.dedup();
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    identities.push(SourceIdentity {
        kind: SourceIdentityKind::JinjaNames,
        index: 0,
        identity: lines.join("\n"),
    });
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

/// Behind the tag `end` that follows `from`: `{% endraw %}`.
fn end_of(text: &str, from: usize, end: &str) -> usize {
    let mut at = from;
    while let Some(next) = text[at..].find("{%") {
        let inner = text[at + next + 2..]
            .trim_start_matches(['-', '+'])
            .trim_start();
        at += next + 2;
        if inner.starts_with(end) {
            return text[at..].find("%}").map_or(text.len(), |end| at + end + 2);
        }
    }
    text.len()
}

/// The words of a tag up to its `close`, which a string or a bracket can hold, too.
fn words<'t>(text: &'t str, from: usize, first: u32, close: &str) -> (Vec<Word<'t>>, usize) {
    let bytes = text.as_bytes();
    let (mut at, mut line) = (from, first);
    let mut found = Vec::new();
    let mut depth = 0_usize;
    while at < bytes.len() {
        let byte = bytes[at];
        let start = at;
        if depth == 0 && text[at..].starts_with(close) {
            return (found, at + 2);
        }
        match byte {
            b'\n' => {
                line += 1;
                at += 1;
                continue;
            }
            b'"' | b'\'' => {
                at += 1;
                while at < bytes.len() && bytes[at] != byte {
                    at += 1 + usize::from(bytes[at] == b'\\');
                }
                at = (at + 1).min(bytes.len());
            }
            _ if byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80 => {
                while at < bytes.len()
                    && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_' || bytes[at] >= 0x80)
                {
                    at += 1;
                }
            }
            _ => {
                match byte {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                at += 1;
            }
        }
        if !byte.is_ascii_whitespace()
            && let Some(word) = text.get(start..at)
        {
            found.push(Word { text: word, line });
            line += memchr::memchr_iter(b'\n', word.as_bytes()).count() as u32;
        }
    }
    (found, bytes.len())
}

pub(super) fn string<'t>(word: &Word<'t>) -> Option<&'t str> {
    ['"', '\'']
        .into_iter()
        .find_map(|mark| word.text.strip_prefix(mark)?.strip_suffix(mark))
        .filter(|text| !text.is_empty() && !text.contains("{{"))
}

pub(super) fn is_name(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
}

/// The templates that an argument names: a string, a list or both sides of a condition. A string
/// that is put together with something else names none.
fn templates<'t>(words: &[Word<'t>]) -> Vec<(&'t str, u32)> {
    let end = words
        .iter()
        .position(|word| matches!(word.text, "import" | "as" | "ignore" | "with" | "without"))
        .unwrap_or(words.len());
    let words = &words[..end];
    let beside = |at: Option<usize>| {
        at.and_then(|at| words.get(at))
            .is_none_or(|word| matches!(word.text, "[" | "]" | "(" | ")" | "," | "if" | "else"))
    };
    let mut condition = false;
    let mut found = Vec::new();
    for (at, word) in words.iter().enumerate() {
        match word.text {
            "if" => condition = true,
            "else" | "," => condition = false,
            _ if !condition && beside(at.checked_sub(1)) && beside(Some(at + 1)) => {
                found.extend(string(word).map(|name| (name, word.line)));
            }
            _ => {}
        }
    }
    found
}

impl<'t> Reader<'t> {
    fn scope(&self) -> Option<u32> {
        self.open.last().and_then(|open| open.scope)
    }

    fn name(&mut self, kind: RefKind, form: &str, name: &str, line: u32) {
        let scope = self.scope();
        self.facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: Some(format!("{JINJA_NAME}{form}").into()),
            scope,
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }

    fn declare(
        &mut self,
        kind: SymKind,
        name: &str,
        signature: String,
        line: u32,
        end: u32,
    ) -> u32 {
        let parent = self.scope();
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            parent,
            line,
            end_line: end,
            signature: signature.as_str().into(),
            exported: true,
            ..Symbol::default()
        });
        self.facts.symbols.len() as u32 - 1
    }

    fn enter(&mut self, tag: &'t str, symbol: Option<u32>) {
        self.open.push(Open {
            tag,
            symbol,
            scope: symbol
                .filter(|_| self.open.len() < DEEPEST)
                .or(self.scope()),
            bound: self.bound.len(),
        });
    }

    fn leave(&mut self, tag: &str, line: u32) {
        let Some(at) = self.open.iter().rposition(|open| open.tag == tag) else {
            return;
        };
        // What an `if` sets stays: it opens no scope.
        if tag != "if" {
            for (name, _) in self
                .bound
                .drain(self.open[at].bound.min(self.bound.len())..)
            {
                if let Some(places) = self.places.get_mut(name) {
                    places.pop();
                }
            }
        }
        for open in self.open.drain(at..) {
            if let Some(symbol) = open.symbol {
                self.facts.symbols[symbol as usize].end_line = line;
            }
        }
    }

    fn statement(&mut self, words: &[Word<'t>]) {
        // `{%-` and `{%+`
        let words = match words {
            [
                Word {
                    text: "-" | "+", ..
                },
                rest @ ..,
            ] => rest,
            words => words,
        };
        let words = match words {
            [
                rest @ ..,
                Word {
                    text: "-" | "+", ..
                },
            ] => rest,
            words => words,
        };
        let Some((&tag, rest)) = words.split_first() else {
            return;
        };
        if let Some(ended) = tag.text.strip_prefix("end") {
            self.leave(ended, tag.line);
            return;
        }
        match tag.text {
            form @ ("extends" | "include") => {
                let found = templates(rest);
                if found.is_empty() {
                    self.expression(rest);
                }
                let alone = rest.iter().any(|word| word.text == "without");
                let form = if alone { "include-alone" } else { form };
                // What is bound here hides the names of the context inside of the include.
                let mut bound: Vec<&str> = self.places.keys().copied().collect();
                bound.retain(|name| self.meaning(name).is_some_and(|import| import.is_none()));
                bound.sort_unstable();
                let bound = bound.join(",");
                for (name, line) in found {
                    self.name(RefKind::Path, form, name, line);
                    self.stated.push(format!("{form}\t{name}\t{bound}"));
                }
            }
            "import" | "from" => self.import(tag.text, rest),
            "block" => {
                let Some(name) = rest.first().filter(|word| is_name(word.text)) else {
                    return;
                };
                let signature = format!("{{% block {} %}}", name.text);
                let symbol = self.declare(SymKind::Const, name.text, signature, tag.line, u32::MAX);
                self.enter("block", Some(symbol));
                self.name(RefKind::Value, "override", name.text, tag.line);
            }
            "macro" => {
                let Some(name) = rest.first().filter(|word| is_name(word.text)) else {
                    return;
                };
                let written: String = rest
                    .iter()
                    .map(|word| word.text)
                    .collect::<Vec<_>>()
                    .join(" ");
                let written = written
                    .replace(" (", "(")
                    .replace("( ", "(")
                    .replace(" )", ")")
                    .replace(" ,", ",");
                let symbol = self.declare(
                    SymKind::Fn,
                    name.text,
                    format!("{{% macro {written} %}}"),
                    tag.line,
                    u32::MAX,
                );
                self.enter("macro", Some(symbol));
                self.parameters(&rest[1..]);
            }
            "call" => {
                // `{% call(user) list(users) %}`
                let own = rest.first().is_some_and(|word| word.text == "(");
                let end = if own { closing(rest, 0) + 1 } else { 0 };
                self.expression(rest.get(end..).unwrap_or(&[]));
                self.enter("call", None);
                self.parameters(rest.get(..end).unwrap_or(&[]));
            }
            "for" => {
                let end = rest
                    .iter()
                    .position(|word| word.text == "in")
                    .unwrap_or(rest.len());
                let value = rest.get(end + 1..).unwrap_or(&[]);
                let test = value
                    .iter()
                    .position(|word| word.text == "if")
                    .unwrap_or(value.len());
                self.expression(&value[..test]);
                self.enter("for", None);
                self.bind(&rest[..end]);
                self.expression(&value[test..]);
            }
            "with" => {
                self.enter("with", None);
                self.assign(rest);
            }
            "set" => {
                let end = rest
                    .iter()
                    .position(|word| word.text == "=")
                    .unwrap_or(rest.len());
                self.expression(rest.get(end + 1..).unwrap_or(&[]));
                let names = &rest[..end];
                // Only the top level exports what it sets.
                let top = self.open.iter().all(|open| open.tag == "if");
                let member = names.iter().any(|word| word.text == ".");
                for word in names
                    .iter()
                    .filter(|word| is_name(word.text))
                    .filter(|_| !member)
                {
                    if top && self.meaning(word.text).is_none() {
                        let signature = format!("{{% set {} %}}", word.text);
                        self.declare(SymKind::Var, word.text, signature, tag.line, tag.line);
                    }
                }
                if end == rest.len() {
                    self.enter("set", None);
                }
                if !member {
                    self.bind(names);
                    // The names of `{% set x %}..{% endset %}` stay behind its end.
                    if end == rest.len()
                        && let Some(open) = self.open.last_mut()
                    {
                        open.bound = self.bound.len();
                    }
                }
            }
            "filter" => {
                self.enter("filter", None);
                if let Some(name) = rest.first() {
                    self.name(RefKind::Call, "filter", name.text, name.line);
                }
                self.expression(rest.get(1..).unwrap_or(&[]));
            }
            "if" => {
                self.expression(rest);
                self.enter("if", None);
            }
            "autoescape" | "trans" => {
                self.enter(tag.text, None);
                self.assign(rest);
            }
            _ => self.expression(rest),
        }
    }

    /// `x = 1, y = x` of `with` and `trans`.
    fn assign(&mut self, words: &[Word<'t>]) {
        let mut names = Vec::new();
        let mut depth = 0_usize;
        for (at, word) in words.iter().enumerate() {
            match word.text {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                "=" if depth == 0
                    && at > 0
                    && words.get(at + 1).is_none_or(|next| next.text != "=") =>
                {
                    names.push(words[at - 1].text);
                }
                _ => {}
            }
        }
        self.expression(words);
        for name in names {
            self.hold(name, None);
        }
    }

    fn hold(&mut self, name: &'t str, import: Option<usize>) {
        self.places.entry(name).or_default().push(self.bound.len());
        self.bound.push((name, import));
    }

    /// What a name is bound to here: an import or a value.
    fn meaning(&self, name: &str) -> Option<Option<usize>> {
        let place = *self.places.get(name)?.last()?;
        self.bound.get(place).map(|&(_, import)| import)
    }

    fn bind(&mut self, words: &[Word<'t>]) {
        let from = self.open.last().map_or(0, |open| open.bound);
        for word in words.iter().filter(|word| is_name(word.text)) {
            let places = self.places.get(word.text);
            let known = places.and_then(|places| places.last()).copied();
            if known.is_none_or(|known| known < from || self.bound[known].1.is_some()) {
                self.hold(word.text, None);
            }
        }
    }

    /// `(name, kind="text")`: values are read outside, names hold inside.
    fn parameters(&mut self, words: &[Word<'t>]) {
        let mut names = Vec::new();
        let mut depth = 0_usize;
        for (at, word) in words.iter().enumerate() {
            match word.text {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                name if depth == 1
                    && is_name(name)
                    && matches!(words[at.saturating_sub(1)].text, "(" | ",") =>
                {
                    names.push(name);
                }
                name if is_name(name) => self.free(name, word.line),
                _ => {}
            }
        }
        for name in names {
            self.hold(name, None);
        }
    }

    fn import(&mut self, tag: &str, words: &[Word<'t>]) {
        let found = templates(words);
        let names: Vec<&'t str> = found.iter().map(|&(name, _)| name).collect();
        for &(name, line) in &found {
            self.name(RefKind::Path, "import", name, line);
        }
        if tag == "import" {
            let alias = words.iter().position(|word| word.text == "as");
            if let Some(alias) = alias.and_then(|at| words.get(at + 1)) {
                self.imports.push(Import {
                    templates: names,
                    name: None,
                });
                self.hold(alias.text, Some(self.imports.len() - 1));
            }
            return;
        }
        let Some(start) = words.iter().position(|word| word.text == "import") else {
            return;
        };
        let end = words[start..]
            .iter()
            .position(|word| matches!(word.text, "with" | "without"))
            .map_or(words.len(), |end| start + end);
        for part in words[start + 1..end].split(|word| word.text == ",") {
            let Some(name) = part.first().filter(|word| is_name(word.text)) else {
                continue;
            };
            let alias = match part {
                [_, Word { text: "as", .. }, alias, ..] => alias.text,
                _ => name.text,
            };
            for template in &names {
                self.name(
                    RefKind::Value,
                    &format!("from:{template}"),
                    name.text,
                    name.line,
                );
                self.stated
                    .push(format!("from\t{template}\t{}\t{alias}", name.text));
            }
            self.imports.push(Import {
                templates: names.clone(),
                name: Some(name.text),
            });
            self.hold(alias, Some(self.imports.len() - 1));
        }
    }

    fn expression(&mut self, words: &[Word<'t>]) {
        let mut at = 0;
        while at < words.len() {
            let word = words[at];
            let before = at.checked_sub(1).map_or("", |at| words[at].text);
            let next = words.get(at + 1);
            let called = next.is_some_and(|next| next.text == "(");
            at += 1;
            if before == "|" && is_name(word.text) {
                // `x | ansible.builtin.combine`
                let mut last = word;
                while words.get(at).is_some_and(|dot| dot.text == ".") && at + 1 < words.len() {
                    last = words[at + 1];
                    at += 2;
                }
                self.name(RefKind::Call, "filter", last.text, last.line);
                continue;
            }
            if !is_name(word.text) || before == "." {
                continue;
            }
            // `x is not vip`
            let test = before == "is" || before == "not" && at >= 3 && words[at - 3].text == "is";
            if test && word.text != "not" {
                if !GIVEN.contains(&word.text) {
                    self.name(RefKind::Call, "test", word.text, word.line);
                }
                continue;
            }
            // `url_for(endpoint='x')`
            if next.is_some_and(|next| next.text == "=")
                && words.get(at + 1).is_none_or(|after| after.text != "=")
                && !matches!(before, "=" | "!" | "<" | ">")
            {
                continue;
            }
            let member = match (next, words.get(at + 1)) {
                (Some(dot), Some(member)) if dot.text == "." => Some(member),
                _ => None,
            };
            if word.text == "self" {
                if let Some(member) = member {
                    self.name(RefKind::Call, "self", member.text, member.line);
                }
                continue;
            }
            if word.text == "super" && called {
                let block = self.open.iter().rev().find(|open| open.tag == "block");
                if let Some(symbol) = block.and_then(|open| open.symbol) {
                    let name = self.facts.symbols[symbol as usize].name.to_string();
                    self.name(RefKind::Call, "super", &name, word.line);
                }
                continue;
            }
            self.used(
                word,
                member,
                words.get(at + if member.is_some() { 2 } else { 0 }),
            );
        }
    }

    /// A name that is read: something imported, a macro, or a value that others hand over.
    fn used(&mut self, word: Word<'t>, member: Option<&Word<'t>>, behind: Option<&Word<'t>>) {
        let meaning = self.meaning(word.text);
        if let Some(Some(import)) = meaning {
            let import = &self.imports[import];
            let (name, called) = match (import.name, member) {
                (Some(name), _) => (name, true),
                (None, Some(member)) => (member.text, behind.is_some_and(|word| word.text == "(")),
                (None, None) => return,
            };
            let kind = if called {
                RefKind::Call
            } else {
                RefKind::Value
            };
            let forms: Vec<String> = import
                .templates
                .iter()
                .map(|it| format!("from:{it}"))
                .collect();
            for form in forms {
                self.name(kind, &form, name, word.line);
            }
            return;
        }
        if meaning.is_some() || GIVEN.contains(&word.text) {
            // `for user in users`: what a loop hands out has methods, too.
            if let Some(member) = member.filter(|_| behind.is_some_and(|word| word.text == "(")) {
                self.name(RefKind::Call, "method", member.text, member.line);
            }
            return;
        }
        let called = member.is_none() && behind.is_some_and(|word| word.text == "(");
        if called {
            self.name(RefKind::Call, "name", word.text, word.line);
        } else {
            self.free(word.text, word.line);
        }
        if let Some(member) = member.filter(|_| behind.is_some_and(|word| word.text == "(")) {
            self.name(RefKind::Call, "method", member.text, member.line);
        }
    }

    /// A name of no template construct: a value of the context.
    fn free(&mut self, name: &str, line: u32) {
        if self.values && !GIVEN.contains(&name) && self.meaning(name).is_none() {
            self.name(RefKind::Value, "name", name, line);
        }
    }
}

/// Index of the bracket that closes the one at `open`.
fn closing(words: &[Word<'_>], open: usize) -> usize {
    let mut depth = 0_usize;
    for (at, word) in words.iter().enumerate().skip(open) {
        match word.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    words.len().saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(text: &str) -> (Vec<String>, Vec<String>) {
        let mut facts = Facts::default();
        add(text, true, &mut facts);
        let symbols = facts
            .symbols
            .iter()
            .map(|it| format!("{} {}-{}", it.signature, it.line, it.end_line));
        let refs = facts.refs.iter().map(|it| {
            let form = it.qualifier.as_deref().unwrap_or("");
            let form = form.strip_prefix(JINJA_NAME).unwrap_or(form);
            format!("{form} {} {}", it.name, it.line)
        });
        (symbols.collect(), refs.collect())
    }

    #[test]
    fn names_of_a_template() {
        let (symbols, refs) = summary(
            "ä{# {% include 'no' %} #}{%- extends 'a.html' -%}\n{% import \"m.html\" as m %}{% from 'm.html' import x as y, z %}\n{% block body %}\n{{ m.field('b') }} {{- y() -}} {{ z }}\n{% raw %}{{ no() }}{% endraw %}\n{% for z in rows if z.ok %}{{ z.link() }}{{ loop.index }}{% endfor %}\n{{ a | cut('}}') | b.c }} {% if a is not odd %}{{ super() }}{{ self.head() }}{% endif %}\n{% endblock %}\n{% macro row(one, two=three) %}{{ one }}{% endmacro %}{% set own = four %}{{ own }}\n{% include ['p.html', 'q.html'] ignore missing %}{% include kind + '.html' %}{% include 'r' if s else 't' %}",
        );
        assert_eq!(
            symbols,
            [
                "{% block body %} 3-8",
                "{% macro row(one, two = three) %} 9-9",
                "{% set own %} 9-9"
            ]
        );
        assert_eq!(
            refs,
            [
                "extends a.html 1",
                "import m.html 2",
                "import m.html 2",
                "from:m.html x 2",
                "from:m.html z 2",
                "override body 3",
                "from:m.html field 4",
                "from:m.html x 4",
                "from:m.html z 4",
                "name rows 6",
                "method link 6",
                "name a 7",
                "filter cut 7",
                "filter c 7",
                "test odd 7",
                "super body 7",
                "self head 7",
                "name three 9",
                "name four 9",
                "include p.html 10",
                "include q.html 10",
                "name kind 10",
                "include r 10",
                "include t 10"
            ]
        );
    }

    #[test]
    fn page_without_tags_keeps_its_places() {
        let text =
            "<script>var ä = {{ a }};{# b\nc #}{% if d %}f({{ e\n}}){% endif %}</script>{% {{";
        let page = page(text);
        assert_eq!(page.len(), text.len());
        assert_eq!(
            page,
            "<script>var ä = _______;    \n              f(____\n  )           </script>{% {{"
        );
    }

    #[test]
    fn cut_templates_end() {
        let text = "{% extends 'a' %}{% block b %}{{ c('d')|e }}{% raw %}{{ f }}{% endraw %}{# g #}{% macro h(i=[1, 2]) %}{% call(j) k(l) %}{% endcall %}{% endmacro %}{% set m %}n{% endset %}";
        for end in 0..=text.len() {
            for part in [&text[..end], &text[end..]] {
                add(part, true, &mut Facts::default());
                page(part);
            }
        }
        for part in [
            "{%",
            "{{ '",
            "{% raw %}",
            "{% block a %}",
            "{% set a = b %}",
            "{{ a(",
            "{#",
        ] {
            let repeated = part.repeat(20_000);
            add(&repeated, true, &mut Facts::default());
            page(&repeated);
        }
    }
}
