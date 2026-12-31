//! Constants whose every read carries a mark: module attributes of Elixir (`@limit`) and macros
//! of Erlang (`?LIMIT`). The mark needs no parser, so one pass over the bytes serves both
//! extraction paths; no local can hide such a name. The pass also reads what both languages write
//! with a mark or a fixed word: functions as values (`&load/1`, `fun load/1`), the arguments of a
//! piped call and `-include_lib`.

use super::constant_reads::{Scopes, line_symbol, value};
use super::engine::Spans;
use crate::domain::facts::{self, Facts, Import, RefKind, SymKind, Symbol};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;

/// Attributes that Elixir and its libraries give a meaning of their own.
const RESERVED: &[&str] = &[
    "after_compile",
    "after_verify",
    "before_compile",
    "behaviour",
    "callback",
    "compile",
    "deprecated",
    "derive",
    "describetag",
    "dialyzer",
    "doc",
    "enforce_keys",
    "external_resource",
    "fallback_to_any",
    "file",
    "for",
    "impl",
    "macrocallback",
    "moduledoc",
    "moduletag",
    "nifs",
    "on_definition",
    "on_load",
    "opaque",
    "optional_callbacks",
    "protocol",
    "shortdoc",
    "since",
    "spec",
    "tag",
    "type",
    "typedoc",
    "typep",
    "vsn",
];

/// Macros that Erlang defines itself.
const PREDEFINED: &[&str] = &[
    "FEATURE_AVAILABLE",
    "FEATURE_ENABLED",
    "FILE",
    "FUNCTION_ARITY",
    "FUNCTION_NAME",
    "LINE",
    "MACHINE",
    "MODULE",
    "MODULE_STRING",
    "OTP_RELEASE",
];

#[derive(PartialEq)]
enum Role {
    Defines,
    Reads,
    /// `@doc`, `@spec`.
    Reserved,
    /// `&Store.load/1`, `fun store:load/1` with this number of arguments.
    Function(u8),
    /// `-include_lib("store/include/row.hrl")`
    Includes,
    /// `{Repo, Row}` of `alias Store.{Repo, Row}`.
    Group,
}

/// A marked name and its first byte.
struct Mark<'s> {
    start: usize,
    name: &'s str,
    role: Role,
}

pub(super) fn add(file_type: FileType, source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let marks = match file_type {
        FileType::Elixir => elixir(text),
        FileType::Erlang => erlang(text),
        _ => return,
    };
    if file_type == FileType::Elixir {
        // The grammar takes `@limit nil` for a call of `limit`.
        facts.refs.retain(|reference| {
            reference.kind != RefKind::Call
                || marks
                    .binary_search_by_key(&(reference.byte as usize), |mark| mark.start)
                    .is_err()
        });
    }
    let comment = if file_type == FileType::Erlang {
        '%'
    } else {
        '#'
    };
    let scopes = Scopes::new(spans);
    if file_type == FileType::Elixir {
        piped(text, facts);
        renamed(text, facts);
        delegated(spans, facts);
        records(text, &scopes, facts);
        templates(text, &scopes, facts);
        before_compile(text, facts);
    }
    let mut defined: FastSet<(Option<u32>, &str)> = FastSet::default();
    let mut seen: FastSet<(Option<u32>, &str)> = FastSet::default();
    let mut lines = Lines {
        text,
        byte: 0,
        line: 1,
    };
    for mark in marks {
        if mark.role == Role::Reserved {
            continue;
        }
        let line = lines.at(mark.start);
        if mark.role == Role::Group {
            grouped(text, &mark, line, &mut facts.imports);
            continue;
        }
        let scope = scopes.at(mark.start);
        if let Role::Function(arity) = mark.role {
            let byte = u32::try_from(mark.start).unwrap_or(facts::NO_BYTE);
            let mut call = value(mark.name, qualifier(text, mark.start), scope, line, byte);
            call.kind = RefKind::Call;
            call.arity = arity;
            facts.refs.push(call);
            continue;
        }
        if mark.role == Role::Includes {
            facts.imports.push(Import {
                spec: mark.name.into(),
                line,
                ..Import::default()
            });
            continue;
        }
        let is_callable = |scope: u32| {
            let symbol = facts.symbols.get(scope as usize);
            symbol.is_some_and(|symbol| symbol.kind().is_callable())
        };
        let mut module = scope;
        while let Some(function) = module.filter(|&scope| is_callable(scope)) {
            module = facts.symbols[function as usize].parent;
        }
        // `@router target` inside `quote` in a function sets it for another module.
        if mark.role == Role::Defines && module == scope {
            if defined.insert((scope, mark.name)) {
                facts.symbols.push(Symbol {
                    parent: scope,
                    exported: file_type == FileType::Erlang,
                    ..line_symbol(text, SymKind::Const, mark.name, mark.start, line, comment)
                });
            }
            continue;
        }
        // An attribute holds from its line on and never inside a nested module.
        if file_type == FileType::Elixir && !defined.contains(&(module, mark.name)) {
            continue;
        }
        if seen.insert((scope, mark.name)) {
            let byte = u32::try_from(mark.start).unwrap_or(facts::NO_BYTE);
            facts.refs.push(value(mark.name, None, scope, line, byte));
        }
    }
}

/// `defrecord :row, id: 1` and `Record.defrecordp(:row, id: 1)` make the macro `row`.
fn records(text: &str, scopes: &Scopes<'_>, facts: &mut Facts) {
    let mut lines = Lines {
        text,
        byte: 0,
        line: 1,
    };
    for at in memchr::memmem::find_iter(text.as_bytes(), b"defrecord") {
        let line_start = text[..at].rfind('\n').map_or(0, |end| end + 1);
        let before = text[line_start..at].trim_start();
        let rest = &text[at + "defrecord".len()..];
        let (private, rest) = match rest.strip_prefix('p') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let written = rest.trim_start_matches([' ', '(']);
        let Some(name) = written.strip_prefix(':').map(|name| name_at(name, 0)) else {
            continue;
        };
        let parent = scopes.at(at);
        let module = parent.and_then(|parent| facts.symbols.get(parent as usize));
        let Some(module) = module.filter(|module| module.kind().is_type()) else {
            continue;
        };
        if !matches!(before, "" | "Record.") || name.is_empty() || rest.len() == written.len() {
            continue;
        }
        facts.symbols.push(Symbol {
            parent,
            owner: module.name,
            exported: !private,
            ..line_symbol(text, SymKind::Method, name, at, lines.at(at), '#')
        });
    }
}

/// `EEx.function_from_file(:defp, :page, "page.eex", [:rows])` makes the function `page`.
fn templates(text: &str, scopes: &Scopes<'_>, facts: &mut Facts) {
    let mut lines = Lines {
        text,
        byte: 0,
        line: 1,
    };
    for at in memchr::memmem::find_iter(text.as_bytes(), b"EEx.function_from_") {
        let rest = &text[at + "EEx.function_from_".len()..];
        let written = rest
            .strip_prefix("file")
            .or_else(|| rest.strip_prefix("string"))
            .map(|rest| rest.trim_start_matches([' ', '(']));
        let Some((kind, name)) = written.and_then(|written| written.split_once(',')) else {
            continue;
        };
        let name = name
            .trim_start()
            .strip_prefix(':')
            .map(|name| name_at(name, 0));
        let parent = scopes.at(at);
        let module = parent.and_then(|parent| facts.symbols.get(parent as usize));
        if let (":def" | ":defp", Some(name), Some(module)) = (kind.trim(), name, module)
            && module.kind().is_type()
            && !name.is_empty()
        {
            facts.symbols.push(Symbol {
                parent,
                owner: module.name,
                exported: kind.trim() == ":def",
                ..line_symbol(text, SymKind::Method, name, at, lines.at(at), '#')
            });
        }
    }
}

/// `@before_compile Store.Compiler` runs a macro of `Store.Compiler` that writes into the module.
fn before_compile(text: &str, facts: &mut Facts) {
    let mut lines = Lines {
        text,
        byte: 0,
        line: 1,
    };
    for at in memchr::memmem::find_iter(text.as_bytes(), b"@before_compile ") {
        let written = text[at + "@before_compile ".len()..].trim_start_matches([' ', '{']);
        let end = written
            .find(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '.')
            .unwrap_or(written.len());
        if written.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            facts.imports.push(Import {
                spec: written[..end].into(),
                line: lines.at(at),
                reexport: true,
                ..Import::default()
            });
        }
    }
}

/// `Store.Repo` of `&Store.Repo.load/1`, `store` of `fun store:load/1`.
fn qualifier(text: &str, name: usize) -> Option<&str> {
    let before = text[..name].strip_suffix(['.', ':'])?;
    let start = before
        .rfind(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '.')
        .map_or(0, |end| end + 1);
    before.get(start..).filter(|path| !path.is_empty())
}

/// `name/2` at `at`, or `path.name/2` with `join` between the names: the byte of the name, the name
/// and the number.
fn counted(text: &str, mut at: usize, join: u8) -> Option<(usize, &str, u8)> {
    let bytes = text.as_bytes();
    loop {
        let mut name = name_at(text, at);
        if name.is_empty() {
            return None;
        }
        if join == b'.' && matches!(bytes.get(at + name.len()), Some(b'?' | b'!')) {
            name = &text[at..at + name.len() + 1];
        }
        let behind = at + name.len();
        match bytes.get(behind) {
            Some(b'/') => {
                let digits = name_at(text, behind + 1);
                return Some((at, name, digits.parse().ok()?));
            }
            Some(&byte) if byte == join => at = behind + 1,
            _ => return None,
        }
    }
}

/// `row |> save(1)` passes two arguments; the parsers leave the number of such calls open.
fn piped(text: &str, facts: &mut Facts) {
    let bytes = text.as_bytes();
    for reference in &mut facts.refs {
        let start = reference.byte as usize;
        if reference.kind != RefKind::Call || !text.is_char_boundary(start) {
            continue;
        }
        if reference.arity != facts::NO_ARITY {
            // `embeds_one :row, Row do` passes the block as well.
            let line = text[..start].rfind('\n').map_or(0, |end| end + 1);
            let end = memchr::memchr(b'\n', &bytes[start..]).map_or(text.len(), |end| start + end);
            if text[line..start].trim().is_empty() && text[start..end].trim_end().ends_with(" do") {
                reference.arity = reference.arity.saturating_add(1).min(facts::NO_ARITY - 1);
            }
            continue;
        }
        let path =
            text[..start].trim_end_matches(|ch: char| ch.is_alphanumeric() || "._@".contains(ch));
        let into = path.trim_end().ends_with("|>");
        let behind = start + reference.name.len();
        let given = match bytes.get(behind) {
            Some(b'(') => arguments(bytes, behind),
            _ if into => {
                let rest = text
                    .get(behind..)
                    .unwrap_or_default()
                    .trim_start_matches([' ', '\t']);
                (rest.is_empty() || rest.starts_with(['\n', '\r', ')', ',', ']', '}', '|', '#']))
                    .then_some(0)
            }
            _ => None,
        };
        if let Some(given) = given {
            reference.arity = given.saturating_add(u8::from(into));
        }
    }
}

/// `alias Store.Repo, as: Rows` and `require Store.Repo, as: Rows` bind `Rows`; what `use Store`
/// brings along comes from the functions of `Store`.
fn renamed(text: &str, facts: &mut Facts) {
    if facts.imports.is_empty() {
        return;
    }
    let lines: Vec<&str> = text.lines().collect();
    for import in &mut facts.imports {
        let first = (import.line as usize).saturating_sub(1);
        let word = lines.get(first).map_or("", |line| line.trim_start());
        import.reexport = word.starts_with("use ");
        if !word.starts_with("alias ") && !word.starts_with("require ") {
            continue;
        }
        let name = lines.iter().skip(first).take(2).find_map(|line| {
            let (_, name) = line.split_once("as: ")?;
            let name = name_at(name.trim_start(), 0);
            name.starts_with(|ch: char| ch.is_ascii_uppercase())
                .then_some((line, name))
        });
        let own = lines
            .get(first)
            .is_some_and(|line| line.trim_end().ends_with(','));
        if let Some((line, name)) = name
            && (own || std::ptr::eq(*line, lines[first]))
        {
            import.alias = Some(name.into());
        }
    }
}

/// `alias Store.{Repo, Row}` is `alias Store.Repo` and `alias Store.Row`.
fn grouped(text: &str, group: &Mark<'_>, line: u32, imports: &mut Vec<Import>) {
    let before = text[..group.start].trim_end_matches('.');
    let start = before
        .rfind(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '.')
        .map_or(0, |end| end + 1);
    let (Some(base), Some(head)) = (before.get(start..), before.get(..start)) else {
        return;
    };
    let word = head.split_whitespace().next_back().unwrap_or_default();
    if base.is_empty() || !matches!(word, "alias" | "import" | "require" | "use") {
        return;
    }
    for part in group.name.split(',') {
        // A comment may stand on the line in front of a name.
        let name = part.trim().rsplit('\n').next().unwrap_or_default().trim();
        let end = name
            .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')))
            .unwrap_or(name.len());
        let name = &name[..end];
        if !name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            continue;
        }
        let module = format!("{base}.{name}");
        imports.push(Import {
            alias: (word == "alias").then(|| module.as_str().into()),
            spec: module.as_str().into(),
            line,
            reexport: word == "use",
            ..Import::default()
        });
    }
}

/// `defdelegate load(row), to: Store, as: :fetch` calls `Store.fetch`.
fn delegated(spans: &Spans, facts: &mut Facts) {
    let mut calls = Vec::new();
    for (index, symbol) in facts.symbols.iter().enumerate() {
        let Some((head, options)) = symbol
            .signature
            .strip_prefix("defdelegate ")
            .filter(|written| !written.ends_with('…'))
            .and_then(|written| written.split_once(" to: "))
        else {
            continue;
        };
        let word = |text: &str, more: &str| -> usize {
            text.find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || more.contains(ch)))
                .unwrap_or(text.len())
        };
        let module = &options[..word(options, ".")];
        let name = match options.split_once("as: :") {
            Some((_, name)) => &name[..word(name, "?!")],
            None => symbol.name.as_str(),
        };
        let (Some(&(start, _)), Ok(scope)) = (spans.get(index), u32::try_from(index)) else {
            continue;
        };
        // `to: unquote(module)` is known only when the macro runs.
        if !module.starts_with(|ch: char| ch.is_ascii_uppercase()) || name.is_empty() {
            continue;
        }
        let byte = u32::try_from(start).unwrap_or(facts::NO_BYTE);
        let mut call = value(name, Some(module), Some(scope), symbol.line, byte);
        call.kind = RefKind::Call;
        call.arity = match head.find('(') {
            Some(open) => arguments(head.as_bytes(), open).unwrap_or(facts::NO_ARITY),
            None => 0,
        };
        calls.push(call);
    }
    facts.refs.extend(calls);
}

/// The number of arguments in the brackets at `open`; none in front of a `do` block, which is one
/// more.
fn arguments(bytes: &[u8], open: usize) -> Option<u8> {
    let (mut depth, mut bits, mut commas) = (0_usize, 0_usize, 0_u8);
    let (mut blocks, mut filled, mut at) = (0_usize, false, open);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'[' | b'{' => {
                filled |= depth > 0;
                depth += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let rest = bytes[at + 1..].trim_ascii_start();
                    return (!rest.starts_with(b"do ") && !rest.starts_with(b"do\n"))
                        .then_some(if filled { commas.saturating_add(1) } else { 0 });
                }
            }
            b'<' if bytes.get(at + 1) == Some(&b'<') => {
                bits += 1;
                filled = true;
                at += 1;
            }
            b'>' if bits > 0 && bytes.get(at + 1) == Some(&b'>') => {
                bits -= 1;
                at += 1;
            }
            b',' if depth == 1 && bits == 0 && blocks == 0 => commas = commas.saturating_add(1),
            b'"' | b'\'' => {
                filled = true;
                let triple = bytes[at..].starts_with(&[byte; 3]);
                let close = &bytes[at..at + if triple { 3 } else { 1 }];
                at = literal_end(bytes, at + close.len(), close, true, None);
                continue;
            }
            b'?' if !is_word(bytes[at - 1]) => {
                filled = true;
                at += if bytes.get(at + 1) == Some(&b'\\') {
                    2
                } else {
                    1
                };
            }
            b'~' if bytes.get(at + 1).is_some_and(u8::is_ascii_alphabetic) => {
                filled = true;
                at += 1;
                while bytes.get(at).is_some_and(u8::is_ascii_alphanumeric) {
                    at += 1;
                }
                let close = match bytes.get(at) {
                    Some(b'(') => b')',
                    Some(b'[') => b']',
                    Some(b'{') => b'}',
                    Some(b'<') => b'>',
                    Some(&quote) => quote,
                    None => return None,
                };
                at = literal_end(bytes, at + 1, &[close], true, None);
                continue;
            }
            // `fn a, b -> .. end` and `do .. end`
            _ if is_word(byte) => {
                filled = true;
                let start = at;
                while bytes.get(at).is_some_and(|&byte| is_word(byte)) {
                    at += 1;
                }
                let key = bytes.get(at) == Some(&b':') || matches!(bytes[start - 1], b':' | b'.');
                match &bytes[start..at] {
                    b"fn" | b"do" if !key => blocks += 1,
                    b"end" if !key => blocks = blocks.saturating_sub(1),
                    _ => {}
                }
                continue;
            }
            b'#' => {
                at = memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |line| at + line);
                continue;
            }
            _ => filled |= !byte.is_ascii_whitespace(),
        }
        at += 1;
    }
    None
}

struct Lines<'s> {
    text: &'s str,
    byte: usize,
    line: u32,
}

impl Lines<'_> {
    /// The line of a byte behind the one asked for before.
    fn at(&mut self, byte: usize) -> u32 {
        let passed = &self.text.as_bytes()[self.byte..byte];
        self.line += memchr::memchr_iter(b'\n', passed).count() as u32;
        self.byte = byte;
        self.line
    }
}

/// The byte behind the literal that opens at `at` and closes with `close`; `inside` gets the
/// range of every `#{..}`, which `level` strings enclose.
fn literal_end(
    bytes: &[u8],
    mut at: usize,
    close: &[u8],
    escapes: bool,
    inside: Option<(&mut Vec<(usize, usize)>, usize)>,
) -> usize {
    let mut inserted = Vec::new();
    let level = inside.as_ref().map_or(0, |&(_, level)| level);
    let end = loop {
        let Some(&byte) = bytes.get(at) else {
            break bytes.len();
        };
        if bytes[at..].starts_with(close) {
            break at + close.len();
        }
        if escapes && byte == b'\\' {
            at += 2;
        } else if inside.is_some() && bytes[at..].starts_with(b"#{") {
            let end = braces_end(bytes, at + 2, level);
            inserted.push((at + 2, end));
            at = end;
        } else {
            at += 1;
        }
    };
    if let Some((inside, _)) = inside {
        inside.extend(inserted);
    }
    end.min(bytes.len())
}

/// Strings inside the code of strings, before the rest of the file counts as text.
const MAX_INSERTED: usize = 32;

/// The byte behind the `}` that closes code opened before `at`.
fn braces_end(bytes: &[u8], mut at: usize, level: usize) -> usize {
    if level > MAX_INSERTED {
        return bytes.len();
    }
    let mut depth = 1usize;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'{' => depth += 1,
            b'}' if depth == 1 => return at + 1,
            b'}' => depth -= 1,
            b'"' => {
                at = literal_end(
                    bytes,
                    at + 1,
                    b"\"",
                    true,
                    Some((&mut Vec::new(), level + 1)),
                );
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// The name that starts at `at`.
fn name_at(text: &str, at: usize) -> &str {
    let bytes = text.as_bytes();
    let length = bytes[at..].iter().take_while(|&&byte| is_word(byte));
    &text[at..at + length.count()]
}

fn elixir(text: &str) -> Vec<Mark<'_>> {
    let bytes = text.as_bytes();
    let mut marks = Vec::new();
    // Code still to read: the file, and what strings insert.
    let mut open = vec![(0, bytes.len())];
    while let Some((mut at, end)) = open.pop() {
        while at < end {
            let behind_word = at > 0 && is_word(bytes[at - 1]);
            match bytes[at] {
                b'#' => at = memchr::memchr(b'\n', &bytes[at..end]).map_or(end, |line| at + line),
                b'"' | b'\'' => {
                    let quote = &bytes[at..=at];
                    let close = match bytes[at..].starts_with(&[quote[0]; 3]) {
                        true => &bytes[at..at + 3],
                        false => quote,
                    };
                    at = literal_end(bytes, at + close.len(), close, true, Some((&mut open, 0)));
                }
                // `~w(a b)` inserts, `~S(a b)` does not.
                b'~' if !behind_word && bytes.get(at + 1).is_some_and(u8::is_ascii_alphabetic) => {
                    let inserts = bytes[at + 1].is_ascii_lowercase();
                    let mut opens = at + 1;
                    while bytes.get(opens).is_some_and(u8::is_ascii_alphanumeric) {
                        opens += 1;
                    }
                    let closing = [match bytes.get(opens) {
                        Some(b'(') => b')',
                        Some(b'[') => b']',
                        Some(b'{') => b'}',
                        Some(b'<') => b'>',
                        Some(&quote @ (b'"' | b'\'' | b'/' | b'|')) => quote,
                        _ => {
                            at = opens;
                            continue;
                        }
                    }; 3];
                    let heredoc =
                        matches!(closing[0], b'"' | b'\'') && bytes[opens..].starts_with(&closing);
                    let close = &closing[..if heredoc { 3 } else { 1 }];
                    let inside = inserts.then_some((&mut open, 0));
                    at = literal_end(bytes, opens + close.len(), close, true, inside);
                }
                // `?"` and `?\n` are characters.
                b'?' if !behind_word => {
                    at += if bytes.get(at + 1) == Some(&b'\\') {
                        3
                    } else {
                        2
                    };
                }
                b'&' if bytes.get(at + 1) != Some(&b'&') => {
                    at += 1;
                    while bytes.get(at) == Some(&b' ') {
                        at += 1;
                    }
                    if let Some((start, name, arity)) = counted(text, at, b'.') {
                        marks.push(Mark {
                            start,
                            name,
                            role: Role::Function(arity),
                        });
                        at = start + name.len();
                    }
                }
                b'{' if at > 0 && bytes[at - 1] == b'.' => {
                    let close = memchr::memchr(b'}', &bytes[at..end]).map_or(end, |to| at + to);
                    marks.push(Mark {
                        start: at,
                        name: &text[at + 1..close],
                        role: Role::Group,
                    });
                    at = close;
                }
                b'@' => {
                    let name = name_at(text, at + 1);
                    if name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_') {
                        marks.push(Mark {
                            start: at + 1,
                            name,
                            role: if RESERVED.contains(&name) {
                                Role::Reserved
                            } else if sets_attribute(text, at, name) {
                                Role::Defines
                            } else {
                                Role::Reads
                            },
                        });
                    }
                    at += 1 + name.len();
                }
                _ => at += 1,
            }
        }
    }
    marks.sort_unstable_by_key(|mark| mark.start);
    marks
}

/// `@limit 5` on a line of its own sets, `@limit -> ..` and `@limit + 1` read.
fn sets_attribute(text: &str, at: usize, name: &str) -> bool {
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let rest = &text[at + 1 + name.len()..];
    let value = rest.trim_start_matches([' ', '\t']);
    let word = value.split(|ch: char| !ch.is_alphanumeric()).next();
    text[line..at].trim().is_empty()
        && value.len() < rest.len()
        && !value.starts_with(|ch: char| "\r\n#=|<>)]}+*/,.&".contains(ch))
        && (!value.starts_with('-') || value[1..].starts_with(|ch: char| ch.is_ascii_digit()))
        && !matches!(
            word,
            Some("do" | "when" | "in" | "and" | "or" | "not" | "end")
        )
}

fn erlang(text: &str) -> Vec<Mark<'_>> {
    let bytes = text.as_bytes();
    let mut marks = Vec::new();
    let mut at = 0;
    let mut line_start = true;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'%' => {
                at = memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |line| at + line);
                continue;
            }
            b'"' | b'\'' => {
                let triple = bytes[at..].starts_with(b"\"\"\"");
                let close = &bytes[at..at + if triple { 3 } else { 1 }];
                at = literal_end(bytes, at + close.len(), close, !triple, None);
                line_start = false;
                continue;
            }
            // `$"` and `$\n` are characters.
            b'$' => {
                at += if bytes.get(at + 1) == Some(&b'\\') {
                    3
                } else {
                    2
                };
                continue;
            }
            b'?' => {
                let name = name_at(text, at + 1);
                if name.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
                    && !PREDEFINED.contains(&name)
                {
                    marks.push(Mark {
                        start: at + 1,
                        name,
                        role: Role::Reads,
                    });
                }
                at += 1 + name.len();
                continue;
            }
            b'f' if text[at..].starts_with("fun ") && (at == 0 || !is_word(bytes[at - 1])) => {
                let begin = at
                    + 4
                    + bytes[at + 4..]
                        .iter()
                        .take_while(|&&byte| byte == b' ')
                        .count();
                if let Some((start, name, arity)) = counted(text, begin, b':')
                    && name.starts_with(|ch: char| ch.is_ascii_lowercase())
                {
                    marks.push(Mark {
                        start,
                        name,
                        role: Role::Function(arity),
                    });
                }
                at = begin;
                line_start = false;
                continue;
            }
            b'-' if line_start => {
                let rest = text[at + 1..].trim_start_matches(' ');
                if let Some(path) = rest
                    .strip_prefix("include_lib")
                    .and_then(|rest| rest.trim_start().strip_prefix('('))
                    .and_then(|rest| rest.trim_start().strip_prefix('"'))
                    && let Some(end) = path.find(['"', '\n'])
                {
                    marks.push(Mark {
                        start: text.len() - path.len(),
                        name: &path[..end],
                        role: Role::Includes,
                    });
                }
                let name = rest
                    .strip_prefix("define")
                    .and_then(|rest| rest.trim_start_matches(' ').strip_prefix('('))
                    .map(str::trim_start);
                if let Some(rest) = name {
                    let start = text.len() - rest.len();
                    let name = name_at(text, start);
                    if !name.is_empty() {
                        marks.push(Mark {
                            start,
                            name,
                            role: Role::Defines,
                        });
                    }
                    at = start + name.len();
                    line_start = false;
                    continue;
                }
            }
            _ => {}
        }
        line_start = byte == b'\n' || (line_start && matches!(byte, b' ' | b'\t' | b'\r'));
        at += 1;
    }
    marks
}
