//! Reads from the tokens of a Python file what names, fields and functions hold and give back
//! (`domain::python_values`), once for both extraction paths.

use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok};
use super::handed::Handed;
use crate::domain::facts::{
    Facts, Import, NO_ARITY, PYTEST_FIXTURE, Ref, RefKind, SourceIdentity, SourceIdentityKind,
    SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;
use crate::domain::python_values::{LONGEST, Local, Locals, Origin, Statement, is_open};
use smallvec::SmallVec;
use std::cell::{Cell, RefCell};
use std::ops::Range;

/// Distinct elements of a display that are read; the rest repeats them in practice.
const DISPLAY_ELEMENTS: usize = 4;
/// Names that an expression follows through the assignments of its function.
const INLINE_DEPTH: usize = 8;
/// What `typing` offers to build a type of others.
const TYPE_FORMS: [&str; 20] = [
    "AsyncGenerator",
    "AsyncIterable",
    "AsyncIterator",
    "Awaitable",
    "Callable",
    "ClassVar",
    "Coroutine",
    "Dict",
    "FrozenSet",
    "Generator",
    "Iterable",
    "Iterator",
    "List",
    "Mapping",
    "Optional",
    "Sequence",
    "Set",
    "Tuple",
    "Type",
    "Union",
];

mod checks;
mod fills;
mod handed;
mod lambdas;

const UNKNOWN: &str = "?";
/// Nested expressions and blocks; Python itself accepts 100 levels of indentation.
const MAX_NESTING: usize = 100;

/// Functions whose result follows from their arguments; only their arguments are kept.
const TRANSPARENT: [&str; 30] = [
    "__new__",
    "aiter",
    "anext",
    "cache",
    "cast",
    "chain",
    "copy",
    "deepcopy",
    "dict",
    "enumerate",
    "filter",
    "frozenset",
    "gather",
    "getattr",
    "iter",
    "list",
    "lru_cache",
    "map",
    "max",
    "min",
    "next",
    "partial",
    "reversed",
    "run",
    "set",
    "sorted",
    "tuple",
    "type",
    "wraps",
    "zip",
];

type Places = SmallVec<[(u32, u32); 2]>;

#[derive(Clone, Copy)]
struct Token {
    kind: Tok,
    start: u32,
    end: u32,
}

/// One logical line.
struct Line {
    tokens: Range<usize>,
    indent: usize,
}

/// A value of a name before its text is complete.
struct Written {
    scope: Option<u32>,
    path: String,
    at: u32,
    places: Places,
    origin: Origin,
    value: String,
}

/// A value whose names are still those of the function.
struct Pending {
    scope: Option<u32>,
    at: u32,
    value: String,
}

struct Function {
    symbol: u32,
    returned: Vec<Pending>,
    yielded: Vec<Pending>,
}

/// The names of the functions of a file, found by their place.
struct Names<'l> {
    locals: &'l Locals<'l>,
    runs: FastMap<(Option<u32>, &'l str), Range<usize>>,
    /// The closed values by the address and the byte of the text, the scope, the function around,
    /// and the depth if its limit cut something off.
    closed: RefCell<FastMap<(ValueKey, Option<usize>), String>>,
    /// How often the limit of the depth ended a value.
    cut: Cell<u32>,
}

type ValueKey = (usize, u32, Option<u32>, Option<u32>);

impl<'l> Names<'l> {
    fn new(locals: &'l Locals<'l>) -> Self {
        Self {
            locals,
            runs: locals.runs(),
            closed: RefCell::default(),
            cut: Cell::default(),
        }
    }
}

/// Block that is being read.
#[derive(Clone)]
struct Block {
    scope: Option<u32>,
    /// The class whose body this is.
    class: Option<u32>,
    /// The class of the enclosing method.
    owner: Option<u32>,
    function: Option<usize>,
    receiver: Option<String>,
    end: u32,
    /// Where values of this block are seen behind it.
    behind: Places,
}

struct Reader<'s, 'f> {
    text: &'s str,
    tokens: Vec<Token>,
    /// The other bracket of a bracket; the enclosing opening bracket of every token.
    mates: Vec<usize>,
    inside: Vec<usize>,
    lines: Vec<Line>,
    symbols: &'f [Symbol],
    spans: &'f Spans,
    written: Vec<Written>,
    functions: Vec<Function>,
    fields: Vec<(u32, String, Pending, bool)>,
    statements: String,
    /// Where a function or class starts, where its header ends and which symbol it is.
    heads: Vec<(u32, u32, u32)>,
    /// Tokens that bind a name instead of reading it.
    binding: Vec<usize>,
    /// Tokens of annotations.
    annotations: RefCell<Vec<Range<usize>>>,
    /// Words inside formatted strings.
    embedded: Vec<Token>,
    /// Fixtures that pytest runs for a function or class: byte, name and symbol.
    requested: Vec<(u32, &'s str, u32)>,
    /// Expressions and blocks around the current one.
    depth: Cell<usize>,
    /// The file binds the name `isinstance` itself.
    own_check: bool,
    /// Module names that something other than an import binds.
    globals: FastSet<&'s str>,
    /// Bytes of the blocks below `if TYPE_CHECKING:` with the tokens of their condition.
    checked: Vec<(Range<usize>, Range<u32>)>,
    fills: fills::Fills,
    handed: Handed,
    /// The names of `__all__`, each behind a comma; none once the source computes them.
    exports: Option<Option<String>>,
}

/// Adds the values of a Python file to its facts.
pub(super) fn add(source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let Some(mut reader) = Reader::new(text, &facts.symbols, spans) else {
        return;
    };
    let module = Block {
        scope: None,
        class: None,
        owner: None,
        function: None,
        receiver: None,
        end: u32::try_from(source.len()).unwrap_or(u32::MAX),
        behind: Places::new(),
    };
    reader.block(0..reader.lines.len(), &module);
    reader.type_only_imports(&mut facts.imports);
    let names = reader.names(&facts.imports, &facts.refs);
    let requested = reader.requested();
    let (types, locals, handed) = reader.finish(&facts.refs, &facts.imports);
    handed.finish(facts);
    facts.refs.extend(names);
    facts.refs.extend(requested);
    let mut identities = facts
        .source_identities
        .take()
        .map_or_else(Vec::new, |items| items.into_vec());
    for (kind, identity) in [
        (SourceIdentityKind::PythonTypes, types),
        (SourceIdentityKind::PythonLocals, locals),
    ] {
        if !identity.is_empty() {
            identities.push(SourceIdentity {
                kind,
                index: 0,
                identity,
            });
        }
    }
    if !identities.is_empty() {
        identities.sort_unstable_by_key(crate::extract::order::identity_key);
        facts.source_identities = Some(identities.into_boxed_slice());
    }
}

/// A receiver as it stands in the source, in the recorded form.
pub fn expression(text: &str) -> String {
    Reader::new(text, &[], &Spans::new()).map_or_else(
        || UNKNOWN.to_owned(),
        |reader| reader.value(0..reader.tokens.len()),
    )
}

/// Text of the f-string that starts at `at`: the index behind its last token.
fn formatted_end(tokens: &[super::fast::lexer::Token], text: &str, at: usize) -> Option<usize> {
    let opens = |token: &super::fast::lexer::Token| text.as_bytes()[token.end as usize - 1] == b'{';
    let mut at = at;
    let mut depth = 0_usize;
    loop {
        let token = tokens.get(at)?;
        match token.kind {
            Tok::Str if token.end > token.start && opens(token) => depth += 1,
            Tok::Str if depth == 0 => return Some(at + 1),
            Tok::Punct => match text.as_bytes()[token.start as usize] {
                b'{' => depth += 1,
                b'}' => depth = depth.checked_sub(1)?,
                _ => {}
            },
            _ => {}
        }
        at += 1;
    }
}

/// `value` ready for a step behind it.
fn grouped(value: &str) -> String {
    let mut depth = 0_i32;
    let plain = !value.starts_with(['~', '&', '*'])
        && value.bytes().all(|byte| {
            match byte {
                b'(' | b'[' | b'{' | b'<' => depth += 1,
                b')' | b']' | b'}' | b'>' => depth -= 1,
                _ => {}
            }
            depth > 0 || byte != b'|'
        });
    if plain {
        value.to_owned()
    } else {
        format!("({value})")
    }
}

/// The distinct alternatives of several values.
fn alternatives(values: impl IntoIterator<Item = String>) -> String {
    let mut found: Vec<String> = Vec::new();
    for value in values {
        if !found.contains(&value) {
            found.push(value);
        }
    }
    let joined = found.join("|");
    if joined.is_empty() || joined.len() > LONGEST {
        UNKNOWN.to_owned()
    } else {
        joined
    }
}

/// Replaces every free name of `value` for which `with` has a value.
fn replaced(value: &str, with: &mut dyn FnMut(&str) -> Option<String>) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'<' {
            let end = value[at..]
                .find('>')
                .map_or(bytes.len(), |end| at + end + 1);
            out.push_str(&value[at..end]);
            at = end;
            continue;
        }
        let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
        if !word(byte) {
            out.push(char::from(byte));
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && word(bytes[at]) {
            at += 1;
        }
        let name = &value[start..at];
        let free = start == 0 || !matches!(bytes[start - 1], b'.' | b'!' | b'@' | b'"');
        match free.then(|| with(name)).flatten() {
            Some(value) => out.push_str(&grouped(&value)),
            None => out.push_str(name),
        }
    }
    out
}

impl<'s, 'f> Reader<'s, 'f> {
    fn new(text: &'s str, symbols: &'f [Symbol], spans: &'f Spans) -> Option<Self> {
        let raw: Vec<_> = Lexer::new_py(text.as_bytes())
            .filter(|token| token.kind != Tok::LineComment)
            .collect();
        let mut tokens: Vec<Token> = Vec::with_capacity(raw.len());
        let mut lines: Vec<Line> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut mates = Vec::with_capacity(raw.len());
        let mut inside = Vec::with_capacity(raw.len());
        let mut continued = false;
        let mut embedded = Vec::new();
        let mut at = 0;
        while at < raw.len() {
            let first = raw[at];
            if first.bad {
                return None;
            }
            let byte = text.as_bytes()[first.start as usize];
            if first.kind == Tok::Punct && byte == b'\\' {
                continued = true;
                at += 1;
                continue;
            }
            let end = if first.kind == Tok::Str {
                formatted_end(&raw, text, at)?
            } else {
                at + 1
            };
            let token = Token {
                kind: first.kind,
                start: first.start,
                end: raw[end - 1].end,
            };
            embedded.extend(
                raw[at..end]
                    .iter()
                    .filter(|token| token.kind == Tok::Word && end > at + 1)
                    .map(|token| Token {
                        kind: Tok::Word,
                        start: token.start,
                        end: token.end,
                    }),
            );
            let before = tokens.last().map_or(0, |token| token.end as usize);
            let gap = &text[before..token.start as usize];
            if tokens.is_empty() || open.is_empty() && !continued && gap.contains('\n') {
                if let Some(line) = lines.last_mut() {
                    line.tokens.end = tokens.len();
                }
                let margin = gap.rsplit('\n').next().unwrap_or_default();
                lines.push(Line {
                    tokens: tokens.len()..raw.len(),
                    indent: margin.bytes().fold(0, |column, byte| match byte {
                        b'\t' => column + 8 - column % 8,
                        _ => column + 1,
                    }),
                });
            }
            continued = false;
            let index = tokens.len();
            mates.push(index);
            inside.push(open.last().copied().unwrap_or(usize::MAX));
            if token.kind == Tok::Punct {
                match byte {
                    b'(' | b'[' | b'{' => open.push(index),
                    b')' | b']' | b'}' => {
                        let start = open.pop()?;
                        mates[start] = index;
                        mates[index] = start;
                        inside[index] = open.last().copied().unwrap_or(usize::MAX);
                    }
                    _ => {}
                }
            }
            tokens.push(token);
            at = end;
        }
        if !open.is_empty() {
            return None;
        }
        if let Some(line) = lines.last_mut() {
            line.tokens.end = tokens.len();
        }
        Some(Self {
            text,
            tokens,
            mates,
            inside,
            lines,
            symbols,
            spans,
            written: Vec::new(),
            functions: Vec::new(),
            fields: Vec::new(),
            statements: String::new(),
            heads: Vec::new(),
            binding: Vec::new(),
            annotations: RefCell::default(),
            embedded,
            requested: Vec::new(),
            depth: Cell::new(0),
            own_check: symbols.iter().any(|symbol| *symbol.name == *"isinstance"),
            globals: FastSet::default(),
            checked: Vec::new(),
            fills: fills::Fills::default(),
            handed: Handed::default(),
            exports: None,
        })
    }

    fn word(&self, at: usize) -> &'s str {
        self.tokens.get(at).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    fn is_name(&self, at: usize) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| token.kind == Tok::Word)
    }

    fn start(&self, at: usize) -> u32 {
        self.tokens
            .get(at)
            .map_or(self.text.len() as u32, |token| token.start)
    }

    fn end(&self, range: &Range<usize>) -> u32 {
        range
            .end
            .checked_sub(1)
            .and_then(|last| self.tokens.get(last))
            .map_or(0, |token| token.end)
    }

    /// The tokens of `range` outside of brackets inside it.
    fn outer(&self, range: Range<usize>) -> impl Iterator<Item = usize> {
        let mut at = range.start;
        std::iter::from_fn(move || {
            let token = (at < range.end).then_some(at)?;
            at = self.mates[token].max(token) + 1;
            Some(token)
        })
    }

    fn find(&self, range: Range<usize>, word: &str) -> Option<usize> {
        self.outer(range).find(|&at| self.word(at) == word)
    }

    /// The parts of `range` between `separator`; an empty part behind the last one is left out.
    fn parts(&self, range: Range<usize>, separator: &str) -> Vec<Range<usize>> {
        let mut parts = Vec::new();
        let mut from = range.start;
        let mut lambda = false;
        for at in self.outer(range.clone()) {
            match self.word(at) {
                "lambda" => lambda = true,
                ":" => lambda = false,
                word if word == separator && !lambda => {
                    parts.push(from..at);
                    from = at + 1;
                }
                _ => {}
            }
        }
        if from < range.end {
            parts.push(from..range.end);
        }
        parts
    }

    /// The colon that ends the header of a compound statement.
    fn header_end(&self, range: Range<usize>) -> Option<usize> {
        let mut lambdas = 0_usize;
        self.outer(range).find(|&at| match self.word(at) {
            "lambda" => {
                lambdas += 1;
                false
            }
            ":" if self.is_walrus(at) => false,
            ":" if lambdas > 0 => {
                lambdas -= 1;
                false
            }
            word => word == ":",
        })
    }

    fn is_walrus(&self, colon: usize) -> bool {
        self.word(colon) == ":"
            && self.word(colon + 1) == "="
            && self.tokens[colon].end == self.tokens[colon + 1].start
    }

    /// `=` that assigns: no part of `==`, `!=`, `<=`, `+=` or `:=`.
    fn assigns(&self, at: usize) -> bool {
        let joined = |left: usize, right: usize| self.tokens[left].end == self.tokens[right].start;
        self.word(at) == "="
            && !(at > 0
                && joined(at - 1, at)
                && self.tokens[at - 1].kind == Tok::Punct
                && !matches!(self.word(at - 1), ")" | "]" | "}"))
            && !(self.word(at + 1) == "=" && joined(at, at + 1))
    }

    /// `self.disk` as path, if the tokens are one.
    fn path(&self, range: Range<usize>) -> Option<String> {
        if range.is_empty() || range.len().is_multiple_of(2) {
            return None;
        }
        let mut path = String::new();
        for (offset, at) in range.enumerate() {
            let dot = self.word(at) == ".";
            if dot != (offset % 2 == 1) || !dot && !self.is_name(at) {
                return None;
            }
            path.push_str(self.word(at));
        }
        Some(path)
    }

    /// The innermost symbol of the file around `byte`, if it has this name.
    fn symbol(&self, byte: u32, name: &str) -> Option<u32> {
        let byte = byte as usize;
        let behind = self.spans.partition_point(|&(start, _)| start <= byte);
        let index = (0..behind)
            .rev()
            .find(|&index| self.spans[index].1 > byte)?;
        (*self.symbols.get(index)?.name == *name)
            .then(|| u32::try_from(index).ok())
            .flatten()
    }

    // ------------------------------------------------------------------ annotations

    /// Whether the text at `at` is a value in an annotation: `Literal["row"]`.
    fn is_literal(&self, at: usize) -> bool {
        let mut depth = 0_usize;
        for before in (0..at).rev() {
            match self.word(before) {
                "]" | ")" => depth += 1,
                "[" if depth == 0 => {
                    return before > 0 && self.word(before - 1) == "Literal";
                }
                "(" if depth == 0 => return false,
                "[" | "(" => depth -= 1,
                _ => {}
            }
        }
        false
    }

    /// `<list[Disk]>` for the annotation in `range`.
    fn annotation(&self, range: Range<usize>) -> String {
        self.annotations.borrow_mut().push(range.clone());
        self.annotated(range)
            .map_or_else(|| UNKNOWN.to_owned(), |text| format!("<{text}>"))
    }

    fn annotated(&self, range: Range<usize>) -> Option<String> {
        let mut text = String::new();
        let mut at = range.start;
        while at < range.end {
            let word = self.word(at);
            match self.tokens[at].kind {
                Tok::Str => {
                    let inner = word.trim_matches(['"', '\'']);
                    let inner: String = inner.split_whitespace().collect();
                    // `"Disk | None"` in quotes; a literal of other text is no type.
                    let part = inner.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric()
                            || matches!(byte, b'_' | b'.' | b'[' | b']' | b',' | b'|')
                            || byte >= 0x80
                    });
                    text.push_str(if part { &inner } else { UNKNOWN });
                }
                Tok::Punct if !matches!(word, "." | "," | "[" | "]" | "|" | "(" | ")") => {
                    return None;
                }
                Tok::Word if matches!(word, "Literal") && self.word(at + 1) == "[" => {
                    text.push_str(UNKNOWN);
                    at = self.mates[at + 1];
                }
                Tok::Word if matches!(word, "if" | "lambda" | "for") => return None,
                _ => text.push_str(word),
            }
            at += 1;
        }
        (!text.is_empty() && text.len() <= LONGEST).then_some(text)
    }

    // ------------------------------------------------------------------ expressions

    fn value(&self, range: Range<usize>) -> String {
        let depth = self.depth.get();
        if depth >= MAX_NESTING {
            return UNKNOWN.to_owned();
        }
        self.depth.set(depth + 1);
        let value = self.whole_value(range);
        self.depth.set(depth);
        if value.len() > LONGEST {
            UNKNOWN.to_owned()
        } else {
            value
        }
    }

    /// What `reply = yield request` gets: the second argument of the `Generator` that the function
    /// around it states as its result.
    fn sent(&self, at: usize) -> Option<String> {
        if self.word(at + 1) == "from" {
            return None;
        }
        let own = self.lines.partition_point(|line| line.tokens.start <= at) - 1;
        let mut indent = self.lines[own].indent;
        let head = self.lines[..own].iter().rev().find(|line| {
            if line.indent >= indent {
                return false;
            }
            indent = line.indent;
            let first = line.tokens.start;
            let defined = first + usize::from(self.word(first) == "async");
            matches!(self.word(defined), "def" | "class")
        })?;
        let arrow = self.outer(head.tokens.clone()).find(|&at| {
            self.word(at) == ">" && self.word(at - 1) == "-" || self.word(at) == "->"
        })?;
        let open = (arrow..head.tokens.end).find(|&at| self.word(at) == "[")?;
        if !matches!(self.word(open - 1), "Generator" | "AsyncGenerator") {
            return None;
        }
        let close = self.mates[open];
        let sent = self.parts(open + 1..close, ",").into_iter().nth(1)?;
        Some(format!("<{}>", self.annotated(sent)?))
    }

    fn whole_value(&self, range: Range<usize>) -> String {
        match self.word(range.start) {
            _ if range.is_empty() => return UNKNOWN.to_owned(),
            "yield" => return self.sent(range.start).unwrap_or_else(|| UNKNOWN.to_owned()),
            "lambda" => return self.function_value(range),
            "*" => return UNKNOWN.to_owned(),
            "not" => return "<bool>".to_owned(),
            _ => {}
        }
        if let Some(condition) = self.find(range.clone(), "if") {
            let Some(other) = self.find(condition..range.end, "else") else {
                return UNKNOWN.to_owned();
            };
            return alternatives([
                self.value(range.start..condition),
                self.value(other + 1..range.end),
            ]);
        }
        let choices = self.parts(range.clone(), "or");
        if choices.len() > 1 {
            let last = choices.len() - 1;
            let values = choices.into_iter().map(|choice| self.value(choice));
            return alternatives(
                values
                    .enumerate()
                    .filter(|(index, value)| *index == last || value != "None")
                    .map(|(_, value)| value),
            );
        }
        if let Some(last) = self.parts(range.clone(), "and").pop()
            && last.start > range.start
        {
            return self.value(last);
        }
        let mut arithmetic = false;
        for at in self.outer(range.clone()) {
            match self.word(at) {
                "in" | "is" | "not" | "<" | ">" | "!" => return "<bool>".to_owned(),
                "=" if self.word(at + 1) == "=" => return "<bool>".to_owned(),
                ":" if self.is_walrus(at) => return self.value(at + 2..range.end),
                "+" | "-" | "*" | "/" | "%" | "@" | "&" | "|" | "^" | "~" => arithmetic = true,
                _ => {}
            }
        }
        if arithmetic {
            // `Disk | Lamp` and `Disk | None` name a type.
            let names = self.parts(range.clone(), "|");
            let named = |part: &Range<usize>| {
                self.path(part.clone()).is_some()
                    && self.word(part.end - 1).starts_with(char::is_uppercase)
            };
            if names.len() > 1
                && names.iter().all(named)
                && let Some(written) = self.annotated(range.clone())
            {
                return format!("<type[{written}]>");
            }
            return match self.tokens[range.start].kind {
                Tok::Str => "<str>".to_owned(),
                _ => self.computed(range),
            };
        }
        let mut from = range.start;
        while self.word(from) == "await" && from < range.end {
            from += 1;
        }
        let mut value = self.primary(from..range.end);
        for _ in range.start..from {
            value = format!("{}!a", grouped(&value));
        }
        value
    }

    /// `^row.page` for `lambda: row.page`; what it takes is unknown here.
    fn function_value(&self, range: Range<usize>) -> String {
        let Some(colon) = self.outer(range.clone()).find(|&at| self.word(at) == ":") else {
            return UNKNOWN.to_owned();
        };
        let takes: Vec<&str> = (range.start + 1..colon)
            .filter(|&at| self.is_name(at))
            .map(|at| self.word(at))
            .collect();
        let gives = replaced(&self.value(colon + 1..range.end), &mut |name| {
            takes.contains(&name).then(|| UNKNOWN.to_owned())
        });
        if gives.contains(UNKNOWN) {
            UNKNOWN.to_owned()
        } else {
            format!("(^{})", grouped(&gives))
        }
    }

    /// `row + other`: what the method for the sign gives.
    fn computed(&self, range: Range<usize>) -> String {
        const SIGNS: [(&str, &str); 7] = [
            ("|", "__or__"),
            ("&", "__and__"),
            ("+", "__add__"),
            ("-", "__sub__"),
            ("*", "__mul__"),
            ("/", "__truediv__"),
            ("@", "__matmul__"),
        ];
        for (sign, method) in SIGNS {
            // The last one is what the others are read before.
            let Some(at) = self
                .outer(range.clone())
                .filter(|&at| at > range.start && self.word(at) == sign)
                .last()
            else {
                continue;
            };
            let left = self.value(range.start..at);
            return if left == UNKNOWN {
                left
            } else {
                format!("{}!{method}", grouped(&left))
            };
        }
        UNKNOWN.to_owned()
    }

    /// The text of a string that is a name: `"row"` as it stands in an index.
    fn key(&self, range: Range<usize>) -> Option<String> {
        let word = self.word(range.start);
        let inner = word.trim_matches(['"', '\'']);
        (range.len() == 1
            && self.tokens[range.start].kind == Tok::Str
            && word.len() == inner.len() + 2
            && !inner.is_empty()
            && inner
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then(|| format!("\"{inner}\""))
    }

    /// `[loaded, more]` awaited at once by `asyncio.gather`.
    fn gathered(&self, range: Range<usize>) -> String {
        let parts = self.parts(range, ",");
        if let [only] = parts.as_slice()
            && self.word(only.start) == "*"
        {
            let all = self.value(only.start + 1..only.end);
            return format!("(&[{}!i!a])", grouped(&all));
        }
        let values: Vec<String> = parts
            .into_iter()
            .take_while(|part| !self.outer(part.clone()).any(|at| self.assigns(at)))
            .map(|part| format!("{}!a", grouped(&self.value(part))))
            .collect();
        format!("(&({},))", values.join(","))
    }

    /// A name, display or call with the steps behind it.
    fn primary(&self, range: Range<usize>) -> String {
        let Some(token) = self.tokens.get(range.start).filter(|_| !range.is_empty()) else {
            return UNKNOWN.to_owned();
        };
        let word = self.word(range.start);
        let mut at = range.start + 1;
        let mut value = match token.kind {
            Tok::Str => {
                while at < range.end && self.tokens[at].kind == Tok::Str {
                    at += 1;
                }
                let prefix = word.split(['"', '\'']).next().unwrap_or_default();
                if prefix.contains(['b', 'B']) {
                    "<bytes>".to_owned()
                } else {
                    "<str>".to_owned()
                }
            }
            Tok::Number => "<int>".to_owned(),
            Tok::Word if matches!(word, "True" | "False") => "<bool>".to_owned(),
            Tok::Word => word.to_owned(),
            Tok::Punct if matches!(word, "(" | "[" | "{") => {
                at = self.mates[range.start] + 1;
                self.display(range.start)
            }
            _ => return UNKNOWN.to_owned(),
        };
        while at < range.end {
            match self.word(at) {
                "." if self.is_name(at + 1) => {
                    value = format!("{}.{}", grouped(&value), self.word(at + 1));
                    at += 2;
                }
                "(" => {
                    let close = self.mates[at];
                    let callee = value.rsplit('.').next().unwrap_or_default();
                    if value == "asyncio.gather" {
                        value = self.gathered(at + 1..close);
                        at = close + 1;
                        continue;
                    }
                    if value == "getattr"
                        && let [object, name] = self.parts(at + 1..close, ",").as_slice()
                        && let Some(name) = self.key(name.clone())
                    {
                        // `getattr(row, "page")`
                        let object = self.value(object.clone());
                        value = format!("{}.{}", grouped(&object), name.trim_matches('"'));
                        at = close + 1;
                        continue;
                    }
                    let arguments = match callee {
                        _ if TRANSPARENT.contains(&callee) => {
                            self.arguments(at + 1..close, callee == "cast")
                        }
                        "TypeVar" => self.type_bound(at + 1..close),
                        "ParamSpec" | "TypeVarTuple" | "super" => String::new(),
                        _ => self.passed(at + 1..close),
                    };
                    value = format!("{}({arguments})", grouped(&value));
                    at = close + 1;
                }
                "[" => {
                    let close = self.mates[at];
                    let index = self.word(at + 1);
                    // `Repo[Disk]`, `Union[Disk, Lamp]`: a type with arguments.
                    let named = value.rsplit('.').next().unwrap_or_default();
                    let standard = matches!(
                        value.as_str(),
                        "list" | "dict" | "set" | "tuple" | "frozenset" | "deque" | "defaultdict"
                    );
                    if (standard || named.starts_with(char::is_uppercase))
                        && named.contains(char::is_lowercase)
                        && self.path(range.start..at).is_some()
                        && let Some(written) = self.annotated(range.start..close + 1)
                    {
                        value = format!("<type[{written}]>");
                        at = close + 1;
                        continue;
                    }
                    let step = if self.find(at + 1..close, ":").is_some() {
                        "[:]".to_owned()
                    } else if close == at + 2 && index.bytes().all(|byte| byte.is_ascii_digit()) {
                        format!("[{index}]")
                    } else if let Some(key) = self.key(at + 1..close) {
                        format!("[{key}]")
                    } else {
                        "[]".to_owned()
                    };
                    value = grouped(&value) + &step;
                    at = close + 1;
                }
                _ => return UNKNOWN.to_owned(),
            }
        }
        value
    }

    /// `<Row>` of `TypeVar("T", bound=Row)`.
    fn type_bound(&self, range: Range<usize>) -> String {
        let bound = self
            .parts(range, ",")
            .into_iter()
            .find(|part| self.word(part.start) == "bound" && self.word(part.start + 1) == "=");
        bound
            .and_then(|part| {
                let text = self.annotated(part.start + 2..part.end)?;
                (!text.contains(UNKNOWN)).then(|| format!("<{text}>"))
            })
            .unwrap_or_default()
    }

    /// Notes the type parameters of `def first[T: Row](..)` and `class Repo[T]`.
    fn type_parameters(&mut self, open: usize) {
        for part in self.parts(open + 1..self.mates[open], ",") {
            let name = self.word(part.start);
            if !self.is_name(part.start) || self.symbols.iter().any(|symbol| *symbol.name == *name)
            {
                continue;
            }
            let end = self
                .outer(part.clone())
                .find(|&at| self.assigns(at))
                .unwrap_or(part.end);
            let bound = (self.word(part.start + 1) == ":")
                .then(|| self.annotated(part.start + 2..end))
                .flatten()
                .filter(|bound| !bound.contains(UNKNOWN) && !bound.contains('('));
            let bound = bound.map_or_else(String::new, |bound| format!("<{bound}>"));
            let value = format!("TypeVar({bound})");
            Statement::Variable(name, &value, false).write(&mut self.statements);
        }
    }

    /// The first positional arguments that can decide what a function of the root gives back:
    /// `build(Disk)`.
    fn passed(&self, range: Range<usize>) -> String {
        const LONGEST_ARGUMENTS: usize = 80;
        let written = self.arguments(range, false);
        let mut known: Vec<&str> = crate::domain::python_values::split(&written, b',')
            .into_iter()
            .map(|value| match value {
                "<str>" | "<bytes>" | "<int>" | "<bool>" | "None" => UNKNOWN,
                value => value,
            })
            .collect();
        while known.last() == Some(&UNKNOWN) {
            known.pop();
        }
        let known = known.join(",");
        if known.len() > LONGEST_ARGUMENTS {
            return String::new();
        }
        known
    }

    /// The first positional arguments of a call.
    fn arguments(&self, range: Range<usize>, cast: bool) -> String {
        let parts = self.parts(range, ",");
        let positional = parts.into_iter().take_while(|part| {
            self.word(part.start) != "*" && !self.outer(part.clone()).any(|at| self.assigns(at))
        });
        let values: Vec<String> = positional
            .take(2)
            .map(|part| {
                if self.find(part.clone(), "for").is_some() {
                    return format!("~{}", grouped(&self.produced(part)));
                }
                match self.annotated(part.clone()) {
                    // `cast("Disk", value)`: a type in quotes.
                    Some(name) if cast && self.tokens[part.start].kind == Tok::Str => {
                        self.annotations.borrow_mut().push(part);
                        format!("<{name}>")
                    }
                    _ => self.value(part),
                }
            })
            .collect();
        values.join(",")
    }

    /// `[Disk()]`, `(disk, lamp)`, `{"a": Disk()}`, `[d.twin for d in disks]`.
    fn display(&self, open: usize) -> String {
        let range = open + 1..self.mates[open];
        let bracket = self.word(open);
        if self.find(range.clone(), "for").is_some() {
            let made = self.produced(range);
            return match bracket {
                "(" => format!("(~{})", grouped(&made)),
                "[" => format!("[{made}]"),
                _ => format!("{{{made}}}"),
            };
        }
        let elements = self.parts(range.clone(), ",");
        match bracket {
            "(" if elements.len() == 1 && self.find(range.clone(), ",").is_none() => {
                format!("({})", self.value(range))
            }
            "(" => {
                let values: Vec<String> =
                    elements.into_iter().map(|part| self.value(part)).collect();
                format!("({},)", values.join(","))
            }
            "[" => format!(
                "[{}]",
                alternatives(
                    elements
                        .into_iter()
                        .take(DISPLAY_ELEMENTS)
                        .map(|part| self.value(part))
                )
            ),
            _ if elements.is_empty() => "{?:?}".to_owned(),
            _ => {
                let mut keys = Vec::new();
                let mut values = Vec::new();
                for part in elements.into_iter().take(DISPLAY_ELEMENTS) {
                    match self.find(part.clone(), ":") {
                        Some(colon) => {
                            keys.push(self.value(part.start..colon));
                            values.push(self.value(colon + 1..part.end));
                        }
                        None if self.word(part.start) == "*" => {
                            keys.push(UNKNOWN.to_owned());
                            values.push(UNKNOWN.to_owned());
                        }
                        None => values.push(self.value(part)),
                    }
                }
                if keys.is_empty() {
                    format!("{{{}}}", alternatives(values))
                } else {
                    // The names of constants say nothing and can be long.
                    let mut keys = alternatives(keys);
                    if keys.contains('.') && !keys.contains(['(', '<']) {
                        keys = UNKNOWN.to_owned();
                    }
                    format!("{{{keys}:{}}}", alternatives(values))
                }
            }
        }
    }

    /// What a comprehension produces, without the names of its loops.
    fn produced(&self, range: Range<usize>) -> String {
        let Some(mut at) = self.find(range.clone(), "for") else {
            return UNKNOWN.to_owned();
        };
        let element = if self.word(at - 1) == "async" {
            range.start..at - 1
        } else {
            range.start..at
        };
        let mut made = match self.find(element.clone(), ":") {
            Some(colon) if !self.is_walrus(colon) => format!(
                "{}:{}",
                self.value(element.start..colon),
                self.value(colon + 1..element.end)
            ),
            _ => self.value(element),
        };
        let mut bound: Vec<(String, String)> = Vec::new();
        for clause in self.loops(range.clone(), &mut at) {
            let mut known = |name: &str| {
                let found = bound.iter().rev().find(|(bound, _)| bound == name)?;
                Some(found.1.clone())
            };
            let source = replaced(&self.value(clause.source.clone()), &mut known);
            let item = self.item(&source, clause.asynchronous);
            for (path, _, value) in self.unpacked(clause.target, &item, None) {
                bound.push((path, value));
            }
        }
        made = replaced(&made, &mut |name| {
            let found = bound.iter().rev().find(|(bound, _)| bound == name)?;
            Some(found.1.clone())
        });
        if made.len() > LONGEST {
            UNKNOWN.to_owned()
        } else {
            made
        }
    }

    fn item(&self, source: &str, asynchronous: bool) -> String {
        format!(
            "{}{}",
            grouped(source),
            if asynchronous { "!A" } else { "!i" }
        )
    }

    /// The `for` clauses of a comprehension from the word `for` at `at`.
    fn loops(&self, range: Range<usize>, at: &mut usize) -> Vec<Clause> {
        let mut clauses = Vec::new();
        let stops: Vec<usize> = self
            .outer(*at..range.end)
            .filter(|&at| matches!(self.word(at), "for" | "in" | "if" | "async"))
            .chain([range.end])
            .collect();
        let mut index = 0;
        while index + 2 < stops.len() {
            if self.word(stops[index]) == "for" && self.word(stops[index + 1]) == "in" {
                clauses.push(Clause {
                    target: stops[index] + 1..stops[index + 1],
                    source: stops[index + 1] + 1..stops[index + 2],
                    asynchronous: self.word(stops[index] - 1) == "async",
                });
                index += 2;
            } else {
                index += 1;
            }
        }
        clauses
    }

    /// The names of an assignment target with their part of `value`.
    fn unpacked(
        &self,
        target: Range<usize>,
        value: &str,
        source: Option<Range<usize>>,
    ) -> Vec<(String, usize, String)> {
        let mut target = target;
        while target.len() > 2
            && matches!(self.word(target.start), "(" | "[")
            && self.mates[target.start] + 1 == target.end
        {
            target = target.start + 1..target.end - 1;
        }
        if self.find(target.clone(), ",").is_none() {
            return self
                .path(target.clone())
                .map(|path| (path, target.start, value.to_owned()))
                .into_iter()
                .collect();
        }
        let targets = self.parts(target.clone(), ",");
        // Every part is shorter than the whole, so this ends for any input.
        if targets.contains(&target) {
            return Vec::new();
        }
        // `a, b = Disk(), Lamp()` names each value.
        let sources = source
            .map(|mut source| {
                if self.word(source.start) == "(" && self.mates[source.start] + 1 == source.end {
                    source = source.start + 1..source.end - 1;
                }
                self.parts(source, ",")
            })
            .filter(|sources| {
                sources.len() == targets.len()
                    && sources.len() > 1
                    && sources.iter().all(|part| self.word(part.start) != "*")
            });
        let mut found = Vec::new();
        for (index, part) in targets.into_iter().enumerate() {
            if self.word(part.start) == "*" {
                let rest = format!("[{}!i]", grouped(value));
                found.extend(self.unpacked(part.start + 1..part.end, &rest, None));
                continue;
            }
            let inner = sources.as_ref().map(|sources| sources[index].clone());
            let value = match &inner {
                Some(source) => self.value(source.clone()),
                None => format!("{}!{index}", grouped(value)),
            };
            found.extend(self.unpacked(part, &value, inner));
        }
        found
    }

    // ------------------------------------------------------------------ statements

    fn write(
        &mut self,
        block: &Block,
        path: String,
        at: u32,
        from: u32,
        origin: Origin,
        value: String,
    ) {
        // The first place is the one where nothing else can be meant; behind the block the name
        // can have come another way, also where the block ends right there.
        let mut places = Places::new();
        places.push((from, block.end));
        for (index, &place) in block.behind.iter().enumerate() {
            match places.last_mut() {
                Some(last) if index > 0 && last.1 == place.0 => last.1 = place.1,
                _ => places.push(place),
            }
        }
        self.write_at(block, path, at, places, origin, value);
    }

    fn write_at(
        &mut self,
        block: &Block,
        path: String,
        at: u32,
        places: Places,
        origin: Origin,
        value: String,
    ) {
        self.own_check |= path == "isinstance";
        self.written.push(Written {
            scope: block.scope,
            path,
            at,
            places,
            origin,
            value,
        });
    }

    /// `path = value` in `block`; the value holds from byte `from`.
    fn assign(
        &mut self,
        block: &Block,
        path: String,
        name: usize,
        (at, from): (u32, u32),
        (value, declared): (String, bool),
    ) {
        if !path.contains('.') {
            self.binding.push(name);
        }
        self.begins(block, &path, &value);
        let pending = |value: String| Pending {
            scope: block.scope,
            at,
            value,
        };
        if let Some(class) = block.class {
            if !path.contains('.') {
                self.fields.push((class, path, pending(value), declared));
            }
            return;
        }
        if block.scope.is_none() && !path.contains('.') {
            self.globals.insert(self.word(name));
            Statement::Variable(&path, &value, declared).write(&mut self.statements);
            return;
        }
        if let Some(owner) = block.owner
            && let Some(field) = block
                .receiver
                .as_deref()
                .and_then(|receiver| path.strip_prefix(receiver)?.strip_prefix('.'))
            && !field.contains('.')
        {
            let field = field.to_owned();
            self.fields
                .push((owner, field, pending(value.clone()), declared));
        }
        let origin = if declared {
            Origin::Declared
        } else {
            Origin::Assigned
        };
        // A declaration holds in the whole block.
        let from = if declared { self.start(name) } else { from };
        self.write(block, path, at, from, origin, value);
    }

    fn block(&mut self, lines: Range<usize>, block: &Block) {
        let depth = self.depth.get();
        if depth >= MAX_NESTING {
            return;
        }
        self.depth.set(depth + 1);
        self.statements(lines, block);
        self.depth.set(depth);
    }

    fn statements(&mut self, lines: Range<usize>, block: &Block) {
        let mut at = lines.start;
        while at < lines.end {
            let indent = self.lines[at].indent;
            let body = |reader: &Self, header: usize| {
                let mut next = header + 1;
                while next < lines.end && reader.lines[next].indent > indent {
                    next += 1;
                }
                header + 1..next
            };
            let mut decorators = Vec::new();
            while at < lines.end && self.word(self.lines[at].tokens.start) == "@" {
                let tokens = self.lines[at].tokens.clone();
                decorators.push(tokens.start + 1..tokens.end);
                at += 1;
            }
            if at >= lines.end {
                break;
            }
            let header = self.lines[at].tokens.clone();
            let suite = body(self, at);
            let asynchronous = self.word(header.start) == "async";
            let first = header.start + usize::from(asynchronous);
            let next = suite.end.max(at + 1);
            match self.word(first) {
                "def" => self.function(first..header.end, suite, block, &decorators, asynchronous),
                "class" => self.class(first..header.end, suite, block, &decorators),
                "if" | "try" | "match" | "for" | "while" | "with"
                    if self.header_end(first..header.end).is_some()
                        && (self.word(first) != "match" || !suite.is_empty()) =>
                {
                    at = self.compound(at, lines.end, block, asynchronous);
                    continue;
                }
                _ => self.simple(header, block),
            }
            at = next;
        }
    }

    /// Whether the last statement of a block leaves it.
    fn leaves(&self, header: Range<usize>, lines: Range<usize>) -> bool {
        let last = if lines.is_empty() {
            let Some(colon) = self.header_end(header.clone()) else {
                return false;
            };
            self.parts(colon + 1..header.end, ";").pop()
        } else {
            let indent = self.lines[lines.start].indent;
            lines
                .rev()
                .find(|&line| self.lines[line].indent <= indent)
                .and_then(|line| self.parts(self.lines[line].tokens.clone(), ";").pop())
        };
        last.is_some_and(|last| {
            matches!(
                self.word(last.start),
                "return" | "raise" | "continue" | "break"
            )
        })
    }

    /// Reads a compound statement with all its clauses and gives the line behind it.
    fn compound(&mut self, from: usize, limit: usize, block: &Block, asynchronous: bool) -> usize {
        let indent = self.lines[from].indent;
        let first = self.lines[from].tokens.start + usize::from(asynchronous);
        let kind = self.word(first);
        // Header line and body lines of every clause.
        let mut clauses: Vec<(usize, Range<usize>)> = Vec::new();
        let mut at = from;
        while at < limit && self.lines[at].indent == indent {
            let word = self.word(self.lines[at].tokens.start);
            let continues = match kind {
                "if" => matches!(word, "elif" | "else"),
                "try" => matches!(word, "except" | "else" | "finally"),
                "for" | "while" => word == "else",
                _ => false,
            };
            if at != from && !continues {
                break;
            }
            let mut next = at + 1;
            while next < limit && self.lines[next].indent > indent {
                next += 1;
            }
            clauses.push((at, at + 1..next));
            at = next;
        }
        let mut subject = None;
        if kind == "match" {
            let (header, body) = clauses[0].clone();
            let head = self.lines[header].tokens.clone();
            self.nested(head.clone(), block);
            if let Some(colon) = self.header_end(head.clone()) {
                subject = Some(self.subject(head.start + 1..colon));
            }
            clauses.clear();
            let mut line = body.start;
            while line < body.end {
                let mut next = line + 1;
                while next < body.end && self.lines[next].indent > self.lines[line].indent {
                    next += 1;
                }
                clauses.push((line, line + 1..next));
                line = next;
            }
        }
        let behind = self.start(
            self.lines
                .get(at)
                .map_or(self.tokens.len(), |line| line.tokens.start),
        );
        let mut left: Vec<checks::Left> = Vec::new();
        for (header, body) in clauses {
            let tokens = self.lines[header].tokens.clone();
            let Some(colon) = self.header_end(tokens.clone()) else {
                self.block(body, block);
                continue;
            };
            let last = if body.is_empty() {
                tokens.clone()
            } else {
                self.lines[body.end - 1].tokens.clone()
            };
            let end = self.start(last.end).min(block.end);
            let word = self.word(tokens.start + usize::from(self.word(tokens.start) == "async"));
            // What a loop leaves by `break` or `return` in its last line, it keeps on other ways.
            let leaves =
                !matches!(word, "for" | "while") && self.leaves(tokens.clone(), body.clone());
            let mut inner = Block {
                class: block.class,
                end,
                behind: Places::new(),
                ..block.clone()
            };
            if kind == "with" && !leaves {
                // Every way behind it leads through its body.
                inner.end = block.end;
                inner.behind.clone_from(&block.behind);
            } else if !leaves {
                // A clause next to this one does not see its values, unless it handles them.
                let from = if matches!(kind, "if" | "match") {
                    behind
                } else {
                    end
                };
                inner.behind.push((from.min(block.end), block.end));
                inner.behind.extend(block.behind.iter().copied());
            }
            let inside = self.start(colon) + 1;
            let head = tokens.start + 1..colon;
            match word {
                "if" | "elif" | "while" => {
                    if word == "if"
                        && block.scope.is_none()
                        && self.word(colon - 1) == "TYPE_CHECKING"
                    {
                        self.checked.push((head.clone(), inside..end));
                    }
                    self.remains(&inner, &left, inside);
                    self.nested(head.clone(), block);
                    let at = self.start(head.start);
                    let (holds, fails) = self.tests(head);
                    for check in &holds {
                        self.apply(&inner, check, &left, at, (inside, inner.end));
                    }
                    if word != "while" {
                        Self::leave(&mut left, fails, at);
                        // Behind `if not isinstance(x, Disk): return` it is one.
                        if leaves && word == "if" {
                            self.remains(block, &left, behind);
                        }
                    }
                }
                "else" if kind == "if" => {
                    self.remains(&inner, &left, inside);
                }
                "for" => {
                    let start = self.lines[header].tokens.start;
                    let asynchronous = self.word(start) == "async";
                    let start = start + usize::from(asynchronous) + 1;
                    if let Some(into) = self.find(start..colon, "in") {
                        let source = into + 1..colon;
                        self.nested(source.clone(), block);
                        let read = if self.find(source.clone(), ",").is_some() {
                            let parts = self.parts(source.clone(), ",").into_iter();
                            format!("[{}]", alternatives(parts.map(|part| self.value(part))))
                        } else {
                            self.value(source.clone())
                        };
                        let item = self.item(&read, asynchronous);
                        let at = self.start(source.start);
                        for (path, name, value) in self.unpacked(start..into, &item, None) {
                            self.assign(&inner, path, name, (at, inside), (value, false));
                        }
                    }
                }
                "with" => {
                    let start = self.lines[header].tokens.start;
                    let asynchronous = self.word(start) == "async";
                    let mut items = start + usize::from(asynchronous) + 1..colon;
                    if self.word(items.start) == "(" && self.mates[items.start] + 1 == items.end {
                        items = items.start + 1..items.end - 1;
                    }
                    for item in self.parts(items, ",") {
                        let target = self.find(item.clone(), "as");
                        let source = item.start..target.unwrap_or(item.end);
                        self.nested(source.clone(), block);
                        let Some(target) = target else { continue };
                        let value = format!(
                            "{}{}",
                            grouped(&self.value(source.clone())),
                            if asynchronous { "!E" } else { "!e" }
                        );
                        let at = self.start(source.start);
                        let from = self.start(item.end);
                        for (path, name, value) in self.unpacked(target + 1..item.end, &value, None)
                        {
                            self.assign(&inner, path, name, (at, from), (value, false));
                        }
                    }
                }
                "except" => {
                    let start = head.start + usize::from(self.word(head.start) == "*");
                    if let Some(target) = self.find(start..colon, "as") {
                        let value = self.classes(start..target);
                        let from = self.start(target + 1);
                        if self.is_name(target + 1) {
                            self.binding.push(target + 1);
                            let mut caught = inner.clone();
                            caught.behind.clear();
                            let name = self.word(target + 1).to_owned();
                            self.write(&caught, name, from, from, Origin::Assigned, value);
                        }
                    }
                }
                "case" => {
                    if let Some(subject) = &mut subject {
                        self.case(head, subject, &inner, inside);
                    }
                }
                _ => {}
            }
            if body.is_empty() {
                for part in self.parts(colon + 1..tokens.end, ";") {
                    self.simple(part, &inner);
                }
            } else {
                self.block(body, &inner);
            }
        }
        at
    }

    /// Where the part of a condition starts that ends at `at`.
    fn part_start(&self, from: usize, at: usize) -> usize {
        let mut start = at;
        while start > from {
            let before = start - 1;
            if matches!(self.word(before), ")" | "]" | "}") {
                start = self.mates[before].max(from);
                continue;
            }
            if matches!(
                self.word(before),
                "and" | "or" | "if" | "else" | "," | "=" | "return" | "assert"
            ) {
                break;
            }
            start = before;
        }
        start
    }

    /// Names bound inside an expression: loops of comprehensions, `:=`, parameters of lambdas and
    /// what `isinstance(x, Disk) and x.spin()` proves.
    fn nested(&mut self, range: Range<usize>, block: &Block) {
        let line_end = self.end(&range);
        for at in range.clone() {
            match self.word(at) {
                "for" if self.inside[at] != usize::MAX && self.inside[at] >= range.start => {
                    let open = self.inside[at];
                    let close = self.mates[open];
                    // Clauses behind the first one are read with it.
                    if self
                        .find(open + 1..at, "for")
                        .is_some_and(|first| first < at)
                    {
                        continue;
                    }
                    // `f(x, y for y in z)` is no valid comprehension; the element starts behind
                    // the last comma or the bracket.
                    let mut first = at;
                    for clause in self.loops(open + 1..close, &mut first) {
                        let item =
                            self.item(&self.value(clause.source.clone()), clause.asynchronous);
                        let at = self.start(clause.source.start);
                        for (path, name, value) in self.unpacked(clause.target.clone(), &item, None)
                        {
                            self.binding.push(name);
                            let mut places = Places::new();
                            places.push((self.start(open), self.start(close)));
                            self.write_at(block, path, at, places, Origin::Own, value);
                        }
                    }
                }
                ":" if at > range.start && self.is_walrus(at) && self.is_name(at - 1) => {
                    let end = match self.inside[at] {
                        usize::MAX => range.end,
                        open => self.mates[open],
                    };
                    let end = self
                        .outer(at + 2..end)
                        .find(|&at| self.word(at) == ",")
                        .unwrap_or(end);
                    let value = self.value(at + 2..end);
                    let name = self.word(at - 1).to_owned();
                    let (read, from) = (self.start(at + 2), self.start(end));
                    self.assign(block, name, at - 1, (read, from), (value, false));
                }
                "lambda" => {
                    let limit = match self.inside[at] {
                        usize::MAX => range.end,
                        open => self.mates[open],
                    };
                    let Some(colon) = self.outer(at + 1..limit).find(|&at| self.word(at) == ":")
                    else {
                        continue;
                    };
                    let end = self
                        .outer(colon + 1..limit)
                        .find(|&at| self.word(at) == ",")
                        .unwrap_or(limit);
                    let parameters = self.parts(at + 1..colon, ",");
                    let mut takes = self.lambda_takes(at, &range, parameters.len());
                    takes.resize(parameters.len(), UNKNOWN.to_owned());
                    for (part, value) in parameters.into_iter().zip(takes) {
                        let name = part.start + usize::from(self.word(part.start) == "*");
                        if self.is_name(name) {
                            self.binding.push(name);
                            let mut places = Places::new();
                            places.push((self.start(colon), self.start(end)));
                            let path = self.word(name).to_owned();
                            let at = self.start(name);
                            let single = name == part.start && name + 1 == part.end;
                            let value = if single { value } else { UNKNOWN.to_owned() };
                            self.write_at(block, path, at, places, Origin::Own, value);
                        }
                    }
                }
                "and" | "or" | "if" => {
                    let (from, limit) = match self.inside[at] {
                        usize::MAX => (range.start, range.end),
                        open if open >= range.start => (open + 1, self.mates[open]),
                        _ => (range.start, range.end),
                    };
                    let word = self.word(at);
                    let (proved, seen) = if word != "if" {
                        // The parts in front of it hold behind their own `and`.
                        let start = self.part_start(from, at);
                        let end = self
                            .outer(at + 1..limit)
                            .find(|&at| {
                                matches!(self.word(at), "if" | "else" | ",")
                                    || word == "and" && self.word(at) == "or"
                            })
                            .unwrap_or(limit);
                        (start..at, (self.start(at), self.start(end).min(line_end)))
                    } else {
                        // `x.spin() if isinstance(x, Disk) else None`
                        let end = self.find(at + 1..limit, "else").unwrap_or(limit);
                        (at + 1..end, (self.start(from), self.start(at)))
                    };
                    let read = self.start(proved.start);
                    let (holds, fails) = self.tests(proved.clone());
                    let first = if word == "or" { &fails } else { &holds };
                    for check in first {
                        self.apply(block, check, &[], read, seen);
                    }
                    // `row.open() if isinstance(row, Row) else row.close()`
                    if word == "if" && proved.end < limit && self.word(proved.end) == "else" {
                        let seen = (self.start(proved.end), self.start(limit).min(line_end));
                        for check in &fails {
                            self.apply(block, check, &[], read, seen);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn simple(&mut self, line: Range<usize>, block: &Block) {
        let statements = self.parts(line, ";");
        for statement in statements {
            self.statement(statement, block);
        }
    }

    fn statement(&mut self, range: Range<usize>, block: &Block) {
        if range.is_empty() {
            return;
        }
        self.nested(range.clone(), block);
        let after = self.end(&range);
        let first = range.start;
        match self.word(first) {
            "return" => {
                let value = if range.len() == 1 {
                    "None".to_owned()
                } else {
                    self.listed(first + 1..range.end)
                };
                let at = self.start(first + 1).min(after);
                if let Some(function) = block.function {
                    self.functions[function].returned.push(Pending {
                        scope: block.scope,
                        at,
                        value,
                    });
                }
                return;
            }
            "assert" => {
                let read = self.start(first + 1);
                for check in &self.tests(first + 1..range.end).0 {
                    self.apply(block, check, &[], read, (after, block.end));
                }
                return;
            }
            "raise" | "del" | "import" | "from" | "global" | "nonlocal" | "pass" | "break"
            | "continue" => return,
            _ => {}
        }
        if let Some(function) = block.function {
            for at in range.clone() {
                if self.word(at) != "yield" || self.word(at + 1) == "from" {
                    continue;
                }
                let end = match self.inside[at] {
                    open if open != usize::MAX && open >= range.start => self.mates[open],
                    _ => range.end,
                };
                let value = if at + 1 == end {
                    "None".to_owned()
                } else {
                    self.listed(at + 1..end)
                };
                let at = self.start(at + 1).min(after);
                self.functions[function].yielded.push(Pending {
                    scope: block.scope,
                    at,
                    value,
                });
            }
        }
        let equal = self.outer(range.clone()).find(|&at| self.assigns(at));
        if self.word(first) == "type"
            && self.is_name(first + 1)
            && matches!(self.word(first + 2), "=" | "[")
            && let Some(equal) = equal
            && let Some(written) = self.annotated(equal + 1..range.end)
        {
            // `type Rows = list[Row]`
            let name = self.word(first + 1);
            let value = format!("<type[{written}]>");
            Statement::Variable(name, &value, false).write(&mut self.statements);
            return;
        }
        if block.scope.is_none() && self.word(first) == "__all__" {
            self.exported(range.clone());
        }
        self.filled_by_call(range.clone(), block);
        let added = self.outer(range.clone()).find(|&at| {
            at > first
                && matches!(self.word(at), "+" | "|")
                && self.word(at + 1) == "="
                && self.tokens[at].end == self.tokens[at + 1].start
        });
        if let Some(sign) = added {
            self.filled_by_value(first..sign, sign + 2..range.end, block);
            return;
        }
        let equals: Vec<usize> = self
            .outer(range.clone())
            .take_while(|&at| self.word(at) != "lambda")
            .filter(|&at| self.assigns(at))
            .collect();
        // `disk: Disk = make()`
        let target = first..equals.first().copied().unwrap_or(range.end);
        let colon = self
            .outer(target)
            .find(|&at| self.word(at) == ":" && !self.is_walrus(at));
        if let Some(colon) = colon {
            let end = equals.first().copied().unwrap_or(range.end);
            let Some(path) = self.path(first..colon).filter(|_| colon < end) else {
                return;
            };
            if self.word(end - 1) == "TypeAlias"
                && block.scope.is_none()
                && let Some(&equal) = equals.first()
                && let Some(written) = self.annotated(equal + 1..range.end)
            {
                // `Rows: TypeAlias = "list[Row]"`
                // Names without quotes are read as values already.
                let quoted = (equal + 1..range.end).filter(|&at| self.tokens[at].kind == Tok::Str);
                let quoted = quoted.map(|at| at..at + 1);
                self.annotations.borrow_mut().extend(quoted);
                self.globals.insert(self.word(first));
                let value = format!("<type[{written}]>");
                Statement::Variable(&path, &value, false).write(&mut self.statements);
                return;
            }
            let declared = self.annotation(colon + 1..end);
            let at = self.start(first);
            self.assign(block, path.clone(), first, (at, at), (declared, true));
            if let Some(&equal) = equals.first() {
                let source = equal + 1..range.end;
                let value = self.value(source.clone());
                let place = (self.start(source.start), after);
                self.begins(block, &path, &value);
                if value != UNKNOWN && (block.scope.is_some() && block.class.is_none()) {
                    self.write(block, path, place.0, place.1, Origin::Assigned, value);
                }
            }
            return;
        }
        let Some(&last) = equals.last() else {
            return;
        };
        let source = last + 1..range.end;
        let value = self.listed(source.clone());
        let at = self.start(source.start);
        let mut from = first;
        for equal in equals {
            if self.word(equal - 1) == "]" && from < equal - 1 {
                self.item_assigned(from..equal, &value, (at, after), block);
                self.filled_by_value(from..equal, source.clone(), block);
            }
            for (path, name, value) in self.unpacked(from..equal, &value, Some(source.clone())) {
                self.assign(block, path, name, (at, after), (value, false));
            }
            from = equal + 1;
        }
    }

    /// Notes what `__all__ = ["a", "b"]`, `__all__ += [..]`, `.append("a")` and `.extend([..])` name.
    fn exported(&mut self, range: Range<usize>) {
        let at = range.start + 1;
        let (from, fresh) = match (self.word(at), self.word(at + 1)) {
            ("=", _) => (at + 1, true),
            (":", _) => match self.outer(range.clone()).find(|&at| self.assigns(at)) {
                Some(equal) => (equal + 1, true),
                None => return,
            },
            ("+", "=") => (at + 2, false),
            (".", "append" | "extend") if self.word(at + 2) == "(" => (at + 2, false),
            _ => {
                self.exports = Some(None);
                return;
            }
        };
        let mut items = from..range.end;
        while matches!(self.word(items.start), "(" | "[")
            && self.mates[items.start] + 1 == items.end
        {
            items = items.start + 1..items.end - 1;
        }
        let known = if fresh {
            Some(String::new())
        } else {
            self.exports.take().flatten()
        };
        self.exports = Some(known.and_then(|mut names| {
            for part in self.parts(items, ",") {
                let word = self.word(part.start);
                let name = word.trim_matches(['"', '\'']);
                if part.len() != 1
                    || self.tokens[part.start].kind != Tok::Str
                    || word.len() != name.len() + 2
                    || name.contains([',', '\t', '\n'])
                {
                    return None;
                }
                names.push(',');
                names.push_str(name);
            }
            Some(names)
        }));
    }

    /// `row["disk"] = Disk()` holds until the next assignment, like `row.disk = Disk()`.
    fn item_assigned(
        &mut self,
        target: Range<usize>,
        value: &str,
        places: (u32, u32),
        block: &Block,
    ) {
        let close = target.end - 1;
        let open = self.mates[close];
        if block.scope.is_none() || block.class.is_some() || open <= target.start {
            return;
        }
        let Some(key) = self.key(open + 1..close) else {
            return;
        };
        if let Some(path) = self.path(target.start..open) {
            let (path, value) = (format!("{path}[{key}]"), value.to_owned());
            self.write(block, path, places.0, places.1, Origin::Assigned, value);
        }
    }

    /// The value of `a, b` without parentheses or of one expression.
    fn listed(&self, range: Range<usize>) -> String {
        if self.find(range.clone(), ",").is_none() {
            return self.value(range);
        }
        let values: Vec<String> = self
            .parts(range, ",")
            .into_iter()
            .map(|part| self.value(part))
            .collect();
        format!("({},)", values.join(","))
    }

    fn class(
        &mut self,
        header: Range<usize>,
        body: Range<usize>,
        block: &Block,
        decorators: &[Range<usize>],
    ) {
        let name = header.start + 1;
        let Some(symbol) = self.symbol(self.start(name), self.word(name)) else {
            return;
        };
        let Some(colon) = self.header_end(header.clone()) else {
            return;
        };
        self.marked_fixtures(decorators, symbol);
        self.heads
            .push((self.start(header.start), self.start(colon), symbol));
        let mut open = name + 1;
        if self.word(open) == "[" {
            // `class Repo[T]:` declares its parameters like `Generic[T]`.
            let names: Vec<&str> = self
                .parts(open + 1..self.mates[open], ",")
                .into_iter()
                .map(|part| self.word(part.start))
                .collect();
            let base = format!("<Generic[{}]>", names.join(","));
            Statement::Base(symbol, &base).write(&mut self.statements);
            self.type_parameters(open);
            open = self.mates[open] + 1;
        }
        if self.word(open) == "(" {
            for part in self.parts(open + 1..self.mates[open], ",") {
                if self.outer(part.clone()).any(|at| self.assigns(at)) {
                    continue;
                }
                let base = self.annotation(part);
                Statement::Base(symbol, &base).write(&mut self.statements);
            }
        }
        let end = self.body_end(&header, &body).min(block.end);
        let inner = Block {
            scope: Some(symbol),
            class: Some(symbol),
            owner: None,
            function: None,
            receiver: None,
            end,
            behind: Places::new(),
        };
        self.suite(colon, header, body, &inner);
    }

    fn body_end(&self, header: &Range<usize>, body: &Range<usize>) -> u32 {
        let last = if body.is_empty() {
            header.end
        } else {
            self.lines[body.end - 1].tokens.end
        };
        self.start(last)
    }

    fn suite(&mut self, colon: usize, header: Range<usize>, body: Range<usize>, inner: &Block) {
        if body.is_empty() {
            self.simple(colon + 1..header.end, inner);
        } else {
            self.block(body, inner);
        }
    }

    fn function(
        &mut self,
        header: Range<usize>,
        body: Range<usize>,
        block: &Block,
        decorators: &[Range<usize>],
        asynchronous: bool,
    ) {
        let name = header.start + 1;
        let Some(symbol) = self.symbol(self.start(name), self.word(name)) else {
            return;
        };
        let Some(open) = self.find(name + 1..header.end, "(") else {
            return;
        };
        let close = self.mates[open];
        let Some(colon) = self.header_end(close..header.end) else {
            return;
        };
        if self.word(name + 1) == "[" {
            self.type_parameters(name + 1);
        }
        self.marked_fixtures(decorators, symbol);
        let start = decorators.first().map_or(header.start, |range| range.start);
        self.heads
            .push((self.start(start), self.start(colon), symbol));
        let decorations: Vec<&str> = decorators
            .iter()
            .map(|decorator| {
                let open = self.find(decorator.clone(), "(");
                self.word(open.unwrap_or(decorator.end) - 1)
            })
            .collect();
        let decorated = |name: &str| decorations.contains(&name);
        const GETTERS: [&str; 5] = [
            "property",
            "cached_property",
            "abstractproperty",
            "hybrid_property",
            "reify",
        ];
        if GETTERS.iter().any(|name| decorated(name)) {
            Statement::Getter(symbol).write(&mut self.statements);
        }
        // Decorators of the standard library whose effect on the result is known.
        const STANDARD: [&str; 11] = [
            "abstractmethod",
            "asynccontextmanager",
            "cache",
            "classmethod",
            "contextmanager",
            "fixture",
            "lru_cache",
            "overload",
            "setter",
            "staticmethod",
            "wraps",
        ];
        for (decorator, name) in decorators.iter().zip(&decorations).rev() {
            if GETTERS.contains(name) || STANDARD.contains(name) {
                continue;
            }
            let value = self.value(decorator.clone());
            if !value.contains(UNKNOWN) {
                Statement::Decorator(symbol, &value).write(&mut self.statements);
            }
        }
        let function = self.functions.len();
        self.functions.push(Function {
            symbol,
            returned: Vec::new(),
            yielded: Vec::new(),
        });
        let mut inner = Block {
            scope: Some(symbol),
            class: None,
            owner: block.class.or(block.owner),
            function: Some(function),
            receiver: block.receiver.clone(),
            end: self.body_end(&header, &body).min(block.end),
            behind: Places::new(),
        };
        let class_method = decorated("classmethod")
            || matches!(
                self.word(name),
                "__new__" | "__init_subclass__" | "__class_getitem__"
            );
        let fixture = decorators
            .iter()
            .zip(&decorations)
            .find(|(_, name)| **name == "fixture")
            .map(|(decorator, _)| decorator.clone());
        let injected = fixture.is_some() || self.word(name).starts_with("test");
        let mut stars = 0;
        // The places behind `*` take keywords alone.
        let (mut place, mut keywords) = (0, false);
        for (index, part) in self.parts(open + 1..close, ",").into_iter().enumerate() {
            let mut at = part.start;
            while self.word(at) == "*" {
                at += 1;
            }
            stars = stars.max(at - part.start);
            keywords |= at > part.start || self.word(at) == "*";
            if !self.is_name(at) {
                continue;
            }
            let default = self.outer(part.clone()).find(|&at| self.assigns(at));
            let end = default.unwrap_or(part.end);
            let annotated = (self.word(at + 1) == ":").then(|| {
                self.annotations.borrow_mut().push(at + 2..end);
                self.annotated(at + 2..end)
            });
            let untyped = annotated.is_none();
            self.binding.push(at);
            let from = self.start(at);
            let path = self.word(at).to_owned();
            if index == 0 && block.class.is_some() && !decorated("staticmethod") {
                let value = if class_method { "@cls" } else { "@self" };
                inner.receiver = Some(path.clone());
                self.write(&inner, path, from, from, Origin::Assigned, value.to_owned());
                if let Some(annotated) = annotated.flatten() {
                    Statement::Parameter(symbol, &format!("<{annotated}>"))
                        .write(&mut self.statements);
                }
                continue;
            }
            let value = match annotated {
                Some(Some(text)) => match at - part.start {
                    1 => format!("<tuple[{text},...]>"),
                    2 => format!("<dict[str,{text}]>"),
                    _ => format!("<{text}>"),
                },
                Some(None) => UNKNOWN.to_owned(),
                None => match default.map(|equal| self.value(equal + 1..part.end)) {
                    Some(value) if value != "None" => alternatives([value]),
                    None if injected && stars == 0 && !self.parametrized(decorators, &path) => {
                        self.requested.push((from, self.word(at), symbol));
                        format!("{PYTEST_FIXTURE}{path}")
                    }
                    _ => UNKNOWN.to_owned(),
                },
            };
            let own = at == part.start && untyped && value == UNKNOWN;
            if own {
                if !keywords {
                    self.handed.takes(symbol, &place.to_string(), &path);
                }
                self.handed.takes(symbol, &format!("{path}:"), &path);
            }
            place += 1;
            if stars == 0 {
                Statement::Parameter(symbol, &value).write(&mut self.statements);
            }
            let origin = if value.starts_with('<') && annotated_origin(&value) {
                Origin::Declared
            } else {
                Origin::Assigned
            };
            // What the calls of the function hand over.
            let value = if own {
                format!("${symbol}_{path}")
            } else {
                value
            };
            self.write(&inner, path, from, from, origin, value);
        }
        let arrow = (close + 1..colon).find(|&at| self.word(at) == ">");
        let declared = arrow.map(|arrow| self.annotation(arrow + 1..colon));
        if block.class.is_none()
            && let Some(around) = block.scope
            && self.has_twin(around, symbol)
        {
            // Each branch defines its own function of this name.
            let (path, value) = (self.word(name).to_owned(), format!("#{symbol}"));
            let at = self.start(name);
            self.write(block, path, at, inner.end, Origin::Assigned, value);
        }
        let before = self.written.len();
        self.suite(colon, header, body, &inner);
        // `self = other()` and `self.__class__ = Other` contradict what the header says.
        let rebound = |member: &str| {
            inner.receiver.as_deref().is_some_and(|receiver| {
                self.written[before..].iter().any(|local| {
                    local.origin == Origin::Assigned
                        && local.scope == Some(symbol)
                        && local.path.strip_prefix(receiver) == Some(member)
                })
            })
        };
        if rebound(".__class__") {
            self.functions[function].returned.clear();
            return;
        }
        let declared = declared.filter(|_| !rebound(""));
        let manager = ["contextmanager", "asynccontextmanager"]
            .iter()
            .any(|name| {
                // A file may define another one of that name.
                decorated(name) && !self.symbols.iter().any(|symbol| *symbol.name == **name)
            });
        let generator = !self.functions[function].yielded.is_empty();
        if let Some(fixture) = fixture {
            let name = self
                .fixture_name(fixture)
                .unwrap_or_else(|| self.word(name));
            Statement::Fixture(symbol, name, generator).write(&mut self.statements);
        }
        let made = &mut self.functions[function];
        let result = match declared {
            Some(declared) if manager => Some(format!("*({declared}!i)")),
            Some(declared) if asynchronous && !generator => Some(format!("&{declared}")),
            Some(declared) => Some(declared),
            None => None,
        };
        if let Some(result) = result {
            made.returned.clear();
            made.yielded.clear();
            if !result.contains(UNKNOWN) || result.len() > 4 {
                Statement::Result(symbol, &result).write(&mut self.statements);
            }
            return;
        }
        // The shape of an inferred result is kept in front of its values.
        let shape = match (manager, generator, asynchronous) {
            (true, ..) => "*",
            (false, true, _) => "~",
            (false, false, true) => "&",
            _ => "",
        };
        if generator {
            made.returned.clear();
        }
        made.returned.insert(
            0,
            Pending {
                scope: None,
                at: 0,
                value: shape.to_owned(),
            },
        );
    }

    // ------------------------------------------------------------------ imports

    /// Whether the function `around` defines another function of the name of `symbol`.
    fn has_twin(&self, around: u32, symbol: u32) -> bool {
        const SEARCHED: usize = 256;
        let end = self.symbols[around as usize].end_line;
        let own = &self.symbols[symbol as usize];
        self.symbols
            .iter()
            .enumerate()
            .skip(around as usize + 1)
            .take(SEARCHED)
            .take_while(|(_, other)| other.line <= end)
            .any(|(index, other)| {
                index != symbol as usize && other.name == own.name && other.parent == own.parent
            })
    }

    /// Whether `@pytest.mark.parametrize("disk, size", ...)` gives the parameter its values.
    fn parametrized(&self, decorators: &[Range<usize>], name: &str) -> bool {
        decorators.iter().flat_map(Clone::clone).any(|at| {
            self.tokens[at].kind == Tok::Str
                && self
                    .word(at)
                    .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                    .any(|word| word == name)
        })
    }

    /// `disk` of `@pytest.fixture(name="disk")`.
    fn fixture_name(&self, decorator: Range<usize>) -> Option<&'s str> {
        let named = decorator
            .clone()
            .find(|&at| self.word(at) == "name" && self.assigns(at + 1))?;
        let text = self.word(named + 2).trim_matches(['"', '\'']);
        (self.tokens.get(named + 2)?.kind == Tok::Str && !text.is_empty()).then_some(text)
    }

    /// Marks the imports below `if TYPE_CHECKING:`, which only annotations see. The name has to be
    /// the one of `typing`, unchanged.
    fn type_only_imports(&self, imports: &mut [Import]) {
        for (condition, block) in &self.checked {
            let head = self.word(condition.start);
            let mut bound = imports.iter().filter(|import| {
                let name = import.alias.as_ref().or(import.names.first());
                name.map_or_else(
                    || import.spec.split('.').next() == Some(head),
                    |name| *name == *head,
                )
            });
            let (Some(import), None) = (bound.next(), bound.next()) else {
                continue;
            };
            let stated = match condition.len() {
                1 => matches!(import.names.as_slice(), [name] if *name == *"TYPE_CHECKING"),
                3 => import.names.is_empty(),
                _ => false,
            };
            let changed = self.globals.contains(head)
                || self
                    .symbols
                    .iter()
                    .any(|symbol| symbol.parent.is_none() && *symbol.name == *head)
                || self
                    .written
                    .iter()
                    .any(|local| local.path.strip_prefix(head) == Some(".TYPE_CHECKING"))
                || self.lines.iter().any(|line| {
                    self.word(line.tokens.start) == "global"
                        && line.tokens.clone().any(|at| self.word(at) == head)
                });
            if !stated || changed || !matches!(import.spec.as_str(), "typing" | "typing_extensions")
            {
                continue;
            }
            let line = |byte: u32| {
                let before = &self.text.as_bytes()[..byte as usize];
                1 + memchr::memchr_iter(b'\n', before).count() as u32
            };
            let last = self.text.as_bytes()[..block.end as usize]
                .iter()
                .rposition(|byte| !byte.is_ascii_whitespace())
                .map_or(block.start, |at| at as u32);
            let lines = line(block.start)..=line(last);
            for import in imports.iter_mut() {
                import.type_only |= lines.contains(&import.line);
            }
        }
    }

    // ------------------------------------------------------------------ names

    /// Reads of functions, classes, constants and imported names that `refs` does not hold yet:
    /// `(404, handler)`, `except Broken`, `State.OPEN`, `field: "Disk"`.
    fn names(&mut self, imports: &[Import], refs: &[Ref]) -> Vec<Ref> {
        let mut visible: FastMap<&str, bool> = FastMap::default();
        for symbol in self.symbols {
            visible.insert(symbol.name.as_str(), true);
        }
        for import in imports {
            match (&import.alias, import.names.first()) {
                (Some(alias), first) => {
                    visible.entry(alias.as_str()).or_insert(first.is_some());
                }
                (None, Some(name)) => {
                    visible.entry(name.as_str()).or_insert(true);
                }
                (None, None) => {}
            }
        }
        let known: FastSet<(u32, &str)> = refs
            .iter()
            .filter(|reference| reference.qualifier.is_none())
            .map(|reference| (reference.byte, reference.name.as_str()))
            .collect();
        let bound: FastSet<(Option<u32>, &str)> = self
            .written
            .iter()
            .map(|local| (local.scope, local.path.as_str()))
            .collect();
        let mut nested: FastSet<(u32, &str)> = FastSet::default();
        for symbol in self.symbols {
            if let Some(parent) = symbol.parent {
                nested.insert((parent, symbol.name.as_str()));
            }
        }
        self.heads.sort_unstable();
        self.binding.sort_unstable();
        let mut annotated = vec![false; self.tokens.len()];
        for range in self.annotations.borrow().iter() {
            annotated[range.clone()].fill(true);
        }
        // `Address = Union["Url", str]`: the texts of an alias are types as well.
        let mut quoted = annotated.clone();
        for line in &self.lines {
            let range = line.tokens.clone();
            let Some(open) = range.clone().find(|&at| self.word(at) == "[") else {
                continue;
            };
            if self.word(range.start + 1) == "="
                && TYPE_FORMS.contains(&self.word(open - 1))
                && (range.start + 2..open - 1)
                    .all(|at| matches!(self.word(at), "typing" | "t" | "."))
            {
                quoted[open..range.end].fill(true);
            }
        }
        let mut found: Vec<(u32, &str, RefKind)> = Vec::new();
        for line in &self.lines {
            let mut first = line.tokens.start;
            if matches!(
                self.word(first),
                "import" | "from" | "global" | "nonlocal" | "del"
            ) {
                continue;
            }
            first += usize::from(self.word(first) == "async");
            let defined = matches!(self.word(first), "def" | "class").then_some(first + 1);
            for at in line.tokens.clone() {
                let token = self.tokens[at];
                let kind = if annotated[at] {
                    RefKind::Type
                } else {
                    RefKind::Value
                };
                if token.kind == Tok::Str && quoted[at] && !self.is_literal(at) {
                    let text = self.word(at);
                    let mut from = 0;
                    for part in text.split(|ch: char| !ch.is_alphanumeric() && ch != '_') {
                        let start = from;
                        from += part.len() + 1;
                        if !part.is_empty() && !text[..start].ends_with('.') {
                            found.push((token.start + start as u32, part, RefKind::Type));
                        }
                    }
                }
                if token.kind != Tok::Word
                    || Some(at) == defined
                    || at > line.tokens.start && self.word(at - 1) == "."
                    || self.binding.binary_search(&at).is_ok()
                    || self.inside[at] != usize::MAX
                        && self.word(self.inside[at]) == "("
                        && self.assigns(at + 1)
                        && matches!(self.word(at - 1), "(" | ",")
                {
                    continue;
                }
                let name = self.word(at);
                // `import numpy as np; np.sum`: the import states the module.
                if self.word(at + 1) != "." || visible.get(name) == Some(&true) {
                    found.push((token.start, name, kind));
                }
            }
        }
        for token in &self.embedded {
            let (start, end) = (token.start as usize, token.end as usize);
            if !self.text[..start].ends_with('.') {
                found.push((token.start, &self.text[start..end], RefKind::Value));
            }
        }
        found.sort_unstable_by_key(|&(byte, ..)| byte);
        let mut lines = LineCount::new(self.text);
        let mut refs = Vec::new();
        for (byte, name, kind) in found {
            if !visible.contains_key(name) || known.contains(&(byte, name)) {
                continue;
            }
            let behind = self
                .spans
                .partition_point(|&(start, _)| start <= byte as usize);
            let scope = (0..behind)
                .rev()
                .find(|&index| self.spans[index].1 > byte as usize)
                .and_then(|index| u32::try_from(index).ok());
            // The header of a function reads the names around it.
            let mut around = scope;
            if self
                .heads
                .iter()
                .any(|&(start, end, symbol)| Some(symbol) == scope && start <= byte && byte < end)
            {
                around = scope.and_then(|scope| self.symbols[scope as usize].parent);
            }
            let mut own = true;
            let mut hidden = false;
            while let Some(index) = around {
                let symbol = &self.symbols[index as usize];
                if own || symbol.kind() != SymKind::Class {
                    if nested.contains(&(index, name)) {
                        break;
                    }
                    if bound.contains(&(Some(index), name)) {
                        hidden = true;
                        break;
                    }
                }
                own = false;
                around = symbol.parent;
            }
            if !hidden {
                refs.push(Ref {
                    kind,
                    name: Name::from(name),
                    qualifier: None,
                    scope,
                    line: lines.at(byte),
                    byte,
                    arity: NO_ARITY,
                });
            }
        }
        refs
    }

    /// `def test_disk(disk):` and `@pytest.mark.usefixtures("disk")` run the fixture `disk`.
    fn requested(&mut self) -> Vec<Ref> {
        self.requested.sort_unstable();
        let mut lines = LineCount::new(self.text);
        self.requested
            .iter()
            .map(|&(byte, name, symbol)| Ref {
                kind: RefKind::Call,
                name: Name::from(name),
                qualifier: Some(Name::from(PYTEST_FIXTURE)),
                scope: Some(symbol),
                line: lines.at(byte),
                byte,
                arity: NO_ARITY,
            })
            .collect()
    }

    fn marked_fixtures(&mut self, decorators: &[Range<usize>], symbol: u32) {
        for decorator in decorators {
            let Some(open) = self.find(decorator.clone(), "(") else {
                continue;
            };
            if self.word(open - 1) != "usefixtures" {
                continue;
            }
            for at in open + 1..self.mates[open] {
                let name = self.word(at).trim_matches(['"', '\'']);
                if self.tokens[at].kind == Tok::Str && !name.is_empty() {
                    self.requested.push((self.start(at), name, symbol));
                }
            }
        }
    }

    // ------------------------------------------------------------------ result

    /// The statements of the file and the values of its functions.
    fn finish(mut self, refs: &[Ref], imports: &[Import]) -> (String, String, Handed) {
        let written = std::mem::take(&mut self.written);
        let locals = Locals::new(
            written
                .iter()
                .map(|local| Local {
                    scope: local.scope,
                    path: &local.path,
                    at: local.at,
                    places: local.places.clone(),
                    origin: local.origin,
                    value: &local.value,
                })
                .collect(),
        );
        let locals = &Names::new(&locals);
        let filled = self.fill(locals);
        let mut statements = std::mem::take(&mut self.statements);
        statements.push_str(&filled);
        if let Some(Some(names)) = &self.exports {
            Statement::Exports(names).write(&mut statements);
        }
        for function in &self.functions {
            let Some((shape, returned)) = function.returned.split_first() else {
                continue;
            };
            let values = if function.yielded.is_empty() {
                returned
            } else {
                &function.yielded
            };
            if values.is_empty() && shape.value.is_empty() {
                continue;
            }
            let value = if values.is_empty() {
                "None".to_owned()
            } else {
                alternatives(
                    values
                        .iter()
                        .map(|value| self.closed(locals, value, Some(function.symbol), 0)),
                )
            };
            if value == UNKNOWN {
                continue;
            }
            let value = if shape.value.is_empty() {
                value
            } else {
                format!("{}{}", shape.value, grouped(&value))
            };
            Statement::Result(function.symbol, &value).write(&mut statements);
        }
        // `Disk.load = other` in the module puts another function in the place of a method.
        for local in locals
            .locals
            .entries()
            .iter()
            .take_while(|local| local.scope.is_none())
        {
            let Some((class, member)) = local.path.split_once('.') else {
                continue;
            };
            let method = self.symbols.iter().position(|symbol| {
                *symbol.name == *member
                    && symbol
                        .parent
                        .is_some_and(|parent| *self.symbols[parent as usize].name == *class)
            });
            if let Some(method) = method.and_then(|method| u32::try_from(method).ok()) {
                Statement::Result(method, UNKNOWN).write(&mut statements);
            }
        }
        let mut seen: Vec<(u32, &str, String)> = Vec::new();
        for (class, name, value, declared) in &self.fields {
            let value = self.closed(locals, value, None, 0);
            let field = (*class, name.as_str(), value);
            if !seen.contains(&field) {
                Statement::Field(*class, name, &field.2, *declared).write(&mut statements);
                seen.push(field);
            }
        }
        let mut handed = std::mem::take(&mut self.handed);
        self.hand_over(refs, imports, locals, &mut handed);
        let mut text = String::new();
        for local in locals.locals.entries() {
            local.write(&mut text);
        }
        (statements, text, handed)
    }

    /// `value` in names of the module, the class and the receiver only, and of what the function
    /// `around` defines.
    fn closed(&self, locals: &Names, value: &Pending, around: Option<u32>, depth: usize) -> String {
        if depth > INLINE_DEPTH {
            locals.cut.set(locals.cut.get() + 1);
            return UNKNOWN.to_owned();
        }
        let closed = replaced(&value.value, &mut |name| {
            self.closed_name(locals, name, value, around, depth)
        });
        if closed.len() > LONGEST {
            UNKNOWN.to_owned()
        } else {
            closed
        }
    }

    /// One of the values of a name, read once: in a chain of names each would be read again for
    /// every use of the last one.
    fn closed_value(
        &self,
        locals: &Names,
        (scope, at): (Option<u32>, u32),
        text: &str,
        around: Option<u32>,
        depth: usize,
    ) -> String {
        let value = (text.as_ptr() as usize, at, scope, around);
        for depth in [None, Some(depth)] {
            if let Some(text) = locals.closed.borrow().get(&(value, depth)) {
                return text.clone();
            }
        }
        let cut = locals.cut.get();
        let pending = Pending {
            scope,
            at,
            value: text.to_owned(),
        };
        let closed = self.closed(locals, &pending, around, depth + 1);
        // What met the limit of the depth holds at this depth alone.
        let depth = (locals.cut.get() != cut).then_some(depth);
        locals
            .closed
            .borrow_mut()
            .insert((value, depth), closed.clone());
        closed
    }

    /// What a name of the function stands for; none for one of the module or the class.
    fn closed_name(
        &self,
        locals: &Names,
        name: &str,
        value: &Pending,
        around: Option<u32>,
        depth: usize,
    ) -> Option<String> {
        let mut scope = value.scope;
        let mut own = true;
        while let Some(index) = scope {
            let symbol = self.symbols.get(index as usize)?;
            if own || symbol.kind() != SymKind::Class {
                let named = locals.runs.get(&(scope, name)).cloned();
                let seen = match named {
                    None => None,
                    Some(named) if own => Locals::among(&locals.locals.entries()[named], value.at),
                    Some(_) => locals.locals.captured(scope, name),
                };
                if let Some(seen) = seen {
                    let mut values: Vec<String> = Vec::new();
                    for &(at, text) in &seen.values {
                        if text == name {
                            continue;
                        }
                        values.push(self.closed_value(locals, (scope, at), text, around, depth));
                    }
                    if let Some((at, text)) = seen.declared
                        && (values.is_empty() || values.iter().any(|value| is_open(value)))
                    {
                        values = vec![self.closed_value(locals, (scope, at), text, around, depth)];
                    }
                    return Some(alternatives(values));
                }
                // A function or class defined inside this one.
                let hidden = self
                    .symbols
                    .iter()
                    .skip(index as usize + 1)
                    .take_while(|inner| inner.line <= symbol.end_line)
                    .any(|inner| inner.parent == Some(index) && *inner.name == *name);
                if hidden && around == scope {
                    return None;
                }
                if hidden && symbol.kind() != SymKind::Class {
                    return Some(UNKNOWN.to_owned());
                }
            }
            own = false;
            scope = symbol.parent;
        }
        None
    }
}

/// Whether a parameter value is one annotation and not the type of a default.
fn annotated_origin(value: &str) -> bool {
    value.find('>') == Some(value.len() - 1)
}

/// Lines of bytes that are asked in ascending order.
struct LineCount<'t> {
    text: &'t str,
    counted: usize,
    line: u32,
}

impl<'t> LineCount<'t> {
    fn new(text: &'t str) -> Self {
        Self {
            text,
            counted: 0,
            line: 1,
        }
    }

    fn at(&mut self, byte: u32) -> u32 {
        let passed = &self.text.as_bytes()[self.counted..byte as usize];
        self.line += memchr::memchr_iter(b'\n', passed).count() as u32;
        self.counted = byte as usize;
        self.line
    }
}

/// One `for` clause of a comprehension.
struct Clause {
    target: Range<usize>,
    source: Range<usize>,
    asynchronous: bool,
}

#[cfg(test)]
mod tests {
    use crate::domain::corpus::FileRecord;
    use crate::domain::facts::SourceIdentityKind;
    use crate::domain::filetype::FileType;
    use crate::domain::role::Role;

    const SOURCE: &str = r#"from typing import TYPE_CHECKING, cast
if TYPE_CHECKING:
    from disks import Disk
class Box(Base[Disk], kind=1):
    lamp: "Lamp | None" = None
    @property
    def disk(self) -> list[Disk]: return self._disk
    async def load(self, a, *rest: int, key=lambda x, y=1: {x: y}):
        self._disk = found = [Disk(n) for n in rest if n] or None
        (one, [two, *more]), self.lamp = (pair(), rest), a if a else Lamp()
        with open(a) as file, lock: yield file
        if isinstance(a, (Disk, Lamp)) and not key: return await a.load()[0][1:]
        try: pass
        except (A, B) as error: raise
        match a:
            case Disk(size=n) | Lamp(): return f"{a!r:>{n}} {one}"
        return (yield), cast("Disk", {**a, 1: 2})
name = lambda self, path, factory=None: Box(path, factory)

def filled[T: Disk](rows: list[T], work: Callable[[T], None]) -> T:
    by, more = {}, []
    by.setdefault("a", []).append(rows[0]); by["b"] = rows; more += rows
    more.sort(key=lambda row: row.spin()); each(more, lambda a, *b: a)
    match rows:
        case [Disk(twin=twin) as first, *rest] | {"disk": first} if twin: more.append(first)
        case Disk() | Lamp(): return rows + more
    if type(rows) is not Disk or not isinstance(rows, (Disk, Lamp)) and rows: return rows
    a, b = await asyncio.gather(load(), *more)
type Disks = list[Disk]
"#;

    fn extract(source: &[u8]) -> crate::domain::facts::Facts {
        let record = FileRecord {
            path: "case.py".into(),
            file_type: Some(FileType::Python),
            size: 0,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Src,
        };
        crate::extract::extract(&record, source)
    }

    /// Truncated, shortened and extended sources end, and so do deep ones.
    #[test]
    fn damaged_and_deep_sources_end() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        let source = SOURCE.as_bytes();
        let facts = extract(source);
        assert!(facts.source_identities.iter().flatten().any(|item| {
            matches!(
                item.kind,
                SourceIdentityKind::PythonTypes | SourceIdentityKind::PythonLocals
            ) && item.identity.contains("self._disk")
        }));
        let mut changed = Vec::with_capacity(source.len() + 8);
        for at in 0..source.len() {
            extract(&source[..at]);
            changed.clear();
            changed.extend_from_slice(&source[..at]);
            changed.extend_from_slice(&source[at + 1..]);
            extract(&changed);
        }
        for at in (0..source.len()).step_by(17) {
            changed.clear();
            changed.extend_from_slice(&source[..at]);
            for piece in [
                "lambda ", ",", "=", ":", "(", "]", "*", " if ", " for ", " and ", " as ", "\n",
            ] {
                changed.truncate(at);
                changed.extend_from_slice(piece.as_bytes());
                changed.extend_from_slice(&source[at..]);
                extract(&changed);
            }
        }
        // Debug frames are many times larger than the ones of a release build.
        let deep = std::thread::Builder::new().stack_size(64 << 20);
        let deep = deep.spawn(|| {
            let deep = 1000;
            let brackets = [
                ("(", ")"),
                ("[", "]"),
                ("f(", ")"),
                ("a if b else ", ""),
                ("await ", ""),
                ("lambda: ", ""),
                ("a + ", ""),
            ];
            for (open, close) in brackets {
                let text = format!("x = {}1{}\n", open.repeat(deep), close.repeat(deep));
                extract(text.as_bytes());
            }
            let nested: String = (0..deep)
                .map(|at| format!("{}if x:\n", " ".repeat(at)))
                .collect();
            extract(nested.as_bytes());
        });
        assert!(deep.is_ok_and(|thread| thread.join().is_ok()));
        proof.keep();
    }
}
