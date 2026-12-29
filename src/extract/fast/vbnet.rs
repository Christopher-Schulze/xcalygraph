//! VB.NET, read without a grammar: a declaration starts a line and a block ends with `End X`.
//! Types, receivers and arguments are recorded in the spelling of C# (`List(Of Row)` as
//! `List<Row>`, `Me` as `this`), so both languages share the rules of the resolver.

use crate::domain::dotnet_text::gives_its_type;
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, Ref,
    RefKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use crate::extract::lang::csharp::using_import;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tok {
    Word,
    Number,
    Str,
    /// An XML literal, or a member of one: `.<row>`, `.@id`.
    Xml,
    Punct,
    /// End of a line, or `:` between two statements.
    Break,
}

#[derive(Clone, Copy, Debug)]
struct Token {
    kind: Tok,
    start: usize,
    end: usize,
    line: u32,
    /// A word of the language.
    keyword: bool,
    /// `[Next]`, a name whatever it says.
    escaped: bool,
}

/// Words that no declaration of a name has in front of an expression, in order.
const KEYWORDS: &[&str] = &[
    "addhandler",
    "addressof",
    "and",
    "andalso",
    "as",
    "await",
    "boolean",
    "byref",
    "byte",
    "byval",
    "call",
    "case",
    "catch",
    "cbool",
    "cbyte",
    "cchar",
    "cdate",
    "cdbl",
    "cdec",
    "char",
    "cint",
    "clng",
    "cobj",
    "const",
    "continue",
    "csbyte",
    "cshort",
    "csng",
    "cstr",
    "ctype",
    "cuint",
    "culng",
    "cushort",
    "date",
    "decimal",
    "dim",
    "directcast",
    "do",
    "double",
    "each",
    "else",
    "elseif",
    "end",
    "endif",
    "erase",
    "error",
    "exit",
    "false",
    "finally",
    "for",
    "function",
    "get",
    "gettype",
    "getxmlnamespace",
    "goto",
    "handles",
    "if",
    "in",
    "integer",
    "is",
    "isnot",
    "let",
    "lib",
    "like",
    "long",
    "loop",
    "me",
    "mod",
    "mybase",
    "myclass",
    "nameof",
    "new",
    "next",
    "not",
    "nothing",
    "object",
    "of",
    "on",
    "option",
    "optional",
    "or",
    "orelse",
    "paramarray",
    "preserve",
    "raiseevent",
    "redim",
    "rem",
    "removehandler",
    "resume",
    "return",
    "sbyte",
    "select",
    "set",
    "short",
    "single",
    "static",
    "step",
    "stop",
    "string",
    "sub",
    "synclock",
    "then",
    "throw",
    "to",
    "true",
    "try",
    "trycast",
    "typeof",
    "uinteger",
    "ulong",
    "until",
    "ushort",
    "using",
    "wend",
    "when",
    "while",
    "with",
    "xor",
    "yield",
];

const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "friend",
    "shared",
    "shadows",
    "partial",
    "mustinherit",
    "notinheritable",
    "mustoverride",
    "overrides",
    "overridable",
    "notoverridable",
    "overloads",
    "readonly",
    "writeonly",
    "async",
    "iterator",
    "default",
    "withevents",
    "static",
    "dim",
    "narrowing",
    "widening",
    "custom",
];

/// Words of a query. A query goes on in front of them and behind them.
const QUERY: &[&str] = &[
    "aggregate",
    "ascending",
    "by",
    "descending",
    "distinct",
    "equals",
    "from",
    "group",
    "into",
    "join",
    "let",
    "on",
    "order",
    "select",
    "skip",
    "take",
    "where",
];

/// Words behind which a line goes on.
const CONTINUES: &[&str] = &[
    "and",
    "andalso",
    "or",
    "orelse",
    "xor",
    "is",
    "isnot",
    "like",
    "mod",
    "in",
    "of",
    "to",
    "addressof",
    "await",
    "from",
    "with",
];

pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Parsed {
    let text = String::from_utf8_lossy(source);
    // Positions of a file that is no UTF-8 would be off.
    let blank;
    let text: &str = match &text {
        std::borrow::Cow::Borrowed(text) => text,
        std::borrow::Cow::Owned(_) => {
            blank = source
                .iter()
                .map(|&byte| {
                    if byte.is_ascii() {
                        char::from(byte)
                    } else {
                        '?'
                    }
                })
                .collect::<String>();
            &blank
        }
    };
    let (tokens, docs) = tokens(text);
    let mut reader = Reader {
        text,
        path,
        hooks,
        tokens: &tokens,
        docs: &docs,
        ends: Vec::new(),
        defs: Vec::new(),
        blocks: Vec::new(),
        statement_start: 0,
        in_lambda: false,
        in_query: false,
        withs: Vec::new(),
        package: Vec::new(),
        refs: Vec::new(),
        bindings: Vec::new(),
        fields: Vec::new(),
        envs: Vec::new(),
        imports: Vec::new(),
        locals: FastSet::default(),
        broken: false,
        elements: FastMap::default(),
    };
    reader.ends = reader.match_brackets();
    reader.broken = (0..tokens.len())
        .any(|index| matches!(reader.at(index), "(" | ")") && reader.other(index).is_none());
    reader.elements = reader.element_types();
    reader.read();
    let mut parsed = reader.finish(capture_identities);
    if capture_sql {
        let literals: Vec<(usize, &str)> = tokens
            .iter()
            .filter(|token| token.kind == Tok::Str && token.end - token.start >= 2)
            .filter_map(|token| {
                let inner = text.get(token.start..token.end)?.trim_start_matches('$');
                let start = token.end - inner.len() + 1;
                Some((start, text.get(start..token.end - 1)?))
            })
            .collect();
        crate::extract::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    parsed
}

/// The tokens, and per line of a `'''` comment its text.
fn tokens(text: &str) -> (Vec<Token>, FastMap<u32, &str>) {
    let bytes = text.as_bytes();
    let mut lexer = Lexer {
        text,
        tokens: Vec::new(),
        docs: FastMap::default(),
        line: 1,
        skip: Vec::new(),
    };
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    while at < bytes.len() {
        at = lexer.next(at, bytes.len());
    }
    let line = lexer.line;
    lexer.push(Tok::Break, bytes.len(), bytes.len(), line);
    (lexer.tokens, lexer.docs)
}

/// Cited-line query only. A complete statement owns each delimiter, even
/// when several statements share a line. Never pair through a broken block.
pub(crate) fn finalizers(text: &str, line: u32) -> Vec<crate::extract::site_guards::Finalizer<'_>> {
    use crate::extract::site_guards::Finalizer;
    let (words, _) = tokens(text);
    // XML text can contain entire lines of apparent statements. The lexical
    // reader has no XML mode. Reject closing tags, comments and CDATA outside
    // strings and comments rather than reading that text as code.
    if words.iter().any(|t| {
        t.kind == Tok::Punct
            && matches!(
                text.as_bytes().get(t.start..t.start + 2),
                Some(b"</" | b"<!" | b"<?")
            )
    }) {
        return Vec::new();
    }
    let mut stack = Vec::new();
    let mut found = Vec::new();
    let keyword = |t: &Token, name: &str| {
        t.kind == Tok::Word
            && !text[..t.start].ends_with('[')
            && text[t.start..t.end].eq_ignore_ascii_case(name)
    };
    let mut statements = words
        .split(|t| t.kind == Tok::Break)
        .filter(|s| !s.is_empty())
        .peekable();
    while let Some(statement) = statements.next() {
        match statement {
            [start] if keyword(start, "Try") => stack.push((start, None)),
            [cleanup] if keyword(cleanup, "Finally") => {
                let Some((_, slot)) = stack.last_mut() else {
                    return Vec::new();
                };
                if slot.is_some() {
                    return Vec::new();
                }
                *slot = Some((cleanup, statements.peek().copied()));
            }
            [end, kind] if keyword(end, "End") && keyword(kind, "Try") => {
                let Some((start, clause)) = stack.pop() else {
                    return Vec::new();
                };
                let Some((cleanup, Some(action))) = clause else {
                    continue;
                };
                if start.line != line && cleanup.line != line {
                    continue;
                }
                if let (Some(first), Some(last)) = (action.first(), action.last())
                    && first.start < end.start
                {
                    if text[start.start..end.start]
                        .lines()
                        .any(|s| s.trim_start().starts_with('#'))
                    {
                        continue;
                    }
                    // The lexer strips identifier brackets for name lookup.
                    let from = first.start
                        - usize::from(
                            first.kind == Tok::Word && text[..first.start].ends_with('['),
                        );
                    let to = last.end
                        + usize::from(last.kind == Tok::Word && text[last.end..].starts_with(']'));
                    found.push(Finalizer {
                        byte: if start.line == line {
                            start.start
                        } else {
                            cleanup.start
                        },
                        entry: start.line,
                        cleanup: cleanup.line,
                        line: first.line,
                        action: &text[from..to],
                    });
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Vec::new();
    }
    found.sort_unstable_by_key(|row| row.byte);
    found
}

struct Lexer<'t> {
    text: &'t str,
    tokens: Vec<Token>,
    docs: FastMap<u32, &'t str>,
    line: u32,
    /// Per open `#If`: whether its lines are read now, and whether a branch was read.
    skip: Vec<(bool, bool)>,
}

impl<'t> Lexer<'t> {
    fn push(&mut self, kind: Tok, start: usize, end: usize, line: u32) {
        let keyword = kind == Tok::Word && is_keyword(&self.text[start..end]);
        self.tokens.push(Token {
            kind,
            start,
            end,
            line,
            keyword,
            escaped: false,
        });
    }

    fn line_starts(&self) -> bool {
        self.tokens
            .last()
            .is_none_or(|last| last.kind == Tok::Break)
    }

    /// Reads one token at `at` and returns the place behind it, always further on.
    fn next(&mut self, at: usize, limit: usize) -> usize {
        let bytes = self.text.as_bytes();
        let line_end = |from: usize| {
            memchr::memchr(b'\n', &bytes[from..limit]).map_or(limit, |offset| from + offset)
        };
        let byte = bytes[at];
        if byte == b'\n' {
            // `_` at the end of a line continues it.
            let joined = self
                .tokens
                .last()
                .is_some_and(|last| &self.text[last.start..last.end] == "_");
            if joined {
                self.tokens.pop();
            } else if !self.line_starts() {
                self.push(Tok::Break, at, at + 1, self.line);
            }
            self.line += 1;
            return at + 1;
        }
        if byte.is_ascii_whitespace() {
            return at + 1;
        }
        if byte == b'#' && self.line_starts() {
            let end = line_end(at);
            self.directive(&self.text[at + 1..end]);
            return end;
        }
        if self.skip.iter().any(|&(read, _)| !read) {
            return line_end(at);
        }
        match byte {
            b'\'' => {
                let end = line_end(at);
                if let Some(doc) = self.text[at..end].strip_prefix("'''")
                    && self.line_starts()
                {
                    self.docs.insert(self.line, doc.trim());
                }
                end
            }
            b'$' if quote_at(bytes, at + 1).is_some() => self.string(at, at + 1, limit, true),
            _ if quote_at(bytes, at).is_some() => self.string(at, at, limit, false),
            // `\u{2018}` and `\u{2019}` open a comment as well.
            0xe2 if matches!(bytes.get(at + 1..at + 3), Some([0x80, 0x98 | 0x99])) => line_end(at),
            b'<' if self.xml_may_start() => match xml(bytes, at, limit) {
                Some((end, values)) => self.xml_literal(at, end, &values),
                None => {
                    self.push(Tok::Punct, at, at + 1, self.line);
                    at + 1
                }
            },
            // `row.<cell>`, `row...<cell>`, `row.@id`
            b'<' | b'@' if self.after_dot() => {
                let from = at + 1 + usize::from(byte == b'@' && bytes.get(at + 1) == Some(&b'<'));
                let mut end = (from..limit)
                    .find(|&end| !is_word(bytes[end]) && !matches!(bytes[end], b'-' | b':' | b'.'))
                    .unwrap_or(limit);
                if byte == b'@' && from == at + 1 {
                    end = (from..limit)
                        .find(|&end| !is_word(bytes[end]) && !matches!(bytes[end], b'-' | b':'))
                        .unwrap_or(limit);
                } else if bytes.get(end) == Some(&b'>') {
                    end += 1;
                }
                self.push(Tok::Xml, at, end, self.line);
                end
            }
            // `#1/31/2020#`
            b'#' if bytes.get(at + 1).is_some_and(u8::is_ascii_digit) => {
                let end = memchr::memchr2(b'#', b'\n', &bytes[at + 1..limit])
                    .map_or(limit, |offset| at + 1 + offset);
                let end = if bytes.get(end) == Some(&b'#') {
                    end + 1
                } else {
                    end
                };
                self.push(Tok::Number, at, end, self.line);
                end
            }
            b'&' if bytes.get(at + 1).zip(bytes.get(at + 2)).is_some_and(
                |(base, digit)| match base {
                    b'H' | b'h' => digit.is_ascii_hexdigit(),
                    b'O' | b'o' => matches!(digit, b'0'..=b'7'),
                    b'B' | b'b' => matches!(digit, b'0' | b'1'),
                    _ => false,
                },
            ) =>
            {
                self.word(at, at + 1, limit, Tok::Number)
            }
            b'0'..=b'9' => {
                let mut end = at + 1;
                while end < limit
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit))
                {
                    end += 1;
                }
                self.push(Tok::Number, at, end, self.line);
                end
            }
            // `[Next]` is a name written like a keyword.
            b'[' => {
                let end = (at + 1..limit)
                    .find(|&end| !is_word(bytes[end]))
                    .unwrap_or(limit);
                if end > at + 1 && bytes.get(end) == Some(&b']') {
                    self.push(Tok::Word, at + 1, end, self.line);
                    if let Some(name) = self.tokens.last_mut() {
                        name.keyword = false;
                        name.escaped = true;
                    }
                    return end + 1;
                }
                self.push(Tok::Punct, at, at + 1, self.line);
                at + 1
            }
            _ if is_word(byte) => {
                let starts = self.line_starts();
                let end = self.word(at, at, limit, Tok::Word);
                if starts && self.text[at..end].eq_ignore_ascii_case("rem") {
                    self.tokens.pop();
                    return line_end(at);
                }
                // `total%`, `name$`: the sign gives the type.
                let typed = match bytes.get(end) {
                    Some(b'%' | b'@') => true,
                    Some(b'$') => quote_at(bytes, end + 1).is_none(),
                    Some(b'!') => !bytes
                        .get(end + 1)
                        .is_some_and(|&next| is_word(next) || next == b'['),
                    _ => false,
                };
                end + usize::from(typed && end < limit)
            }
            b':' if bytes.get(at + 1) != Some(&b'=') => {
                if !self.line_starts() {
                    self.push(Tok::Break, at, at + 1, self.line);
                }
                at + 1
            }
            _ => {
                self.push(Tok::Punct, at, at + 1, self.line);
                at + 1
            }
        }
    }

    /// Whether an XML literal can stand here: where a value starts. In front of a declaration or
    /// parameter `<` opens an attribute.
    fn xml_may_start(&self) -> bool {
        let Some(last) = self.tokens.last() else {
            return false;
        };
        match &self.text[last.start..last.end] {
            "=" | "&" | "+" | "{" => last.kind == Tok::Punct,
            "(" | "," => {
                let statement = self
                    .tokens
                    .iter()
                    .rev()
                    .take_while(|token| token.kind != Tok::Break)
                    .last();
                last.kind == Tok::Punct && !statement.is_some_and(|first| self.declares(first))
            }
            word => {
                last.kind == Tok::Word
                    && !last.escaped
                    && ["return", "in", "then", "else", "yield", "select"]
                        .iter()
                        .any(|known| known.eq_ignore_ascii_case(word))
            }
        }
    }

    /// Whether the statement with this first token declares something with parameters.
    fn declares(&self, first: &Token) -> bool {
        let word = &self.text[first.start..first.end];
        word == "<"
            || MODIFIERS
                .iter()
                .filter(|known| !matches!(**known, "dim" | "static"))
                .chain(&[
                    "sub", "function", "property", "operator", "declare", "delegate", "event",
                    "set",
                ])
                .any(|known| known.eq_ignore_ascii_case(word))
    }

    fn after_dot(&self) -> bool {
        self.tokens
            .last()
            .is_some_and(|last| last.kind == Tok::Punct && &self.text[last.start..last.end] == ".")
    }

    /// Notes an XML literal and reads the values inside of its `<%= .. %>`.
    fn xml_literal(&mut self, start: usize, end: usize, values: &[(usize, usize)]) -> usize {
        let line = self.line;
        self.push(Tok::Xml, start, end, line);
        let bytes = self.text.as_bytes();
        let mut counted = start;
        for &(from, to) in values {
            self.count_lines(counted, from);
            counted = to;
            // `%` keeps the values apart.
            self.push(Tok::Punct, from - 2, from - 1, self.line);
            let first = self.tokens.len();
            let mut inside = from;
            while inside < to {
                inside = self.next(inside, to);
            }
            // The value ends with `%>`, not with its line.
            let value = self.tokens.split_off(first);
            self.tokens
                .extend(value.into_iter().filter(|token| token.kind != Tok::Break));
            self.push(Tok::Punct, to, (to + 1).min(bytes.len()), self.line);
        }
        self.count_lines(counted, end);
        end
    }

    fn count_lines(&mut self, from: usize, to: usize) {
        let breaks = memchr::memchr_iter(b'\n', &self.text.as_bytes()[from..to]).count();
        self.line += u32::try_from(breaks).unwrap_or(0);
    }

    fn word(&mut self, start: usize, from: usize, limit: usize, kind: Tok) -> usize {
        let bytes = self.text.as_bytes();
        let end = (from..limit)
            .find(|&end| !is_word(bytes[end]))
            .unwrap_or(limit);
        self.push(kind, start, end, self.line);
        end
    }

    /// A string whose quote stands at `quote`; the values inside of `$"{a.Name}"` are read too.
    fn string(&mut self, start: usize, quote: usize, limit: usize, filled: bool) -> usize {
        let bytes = self.text.as_bytes();
        let line = self.line;
        let mut at = quote + quote_at(bytes, quote).unwrap_or(1);
        let mut behind = limit;
        let mut holes: Vec<(usize, usize, usize, u32)> = Vec::new();
        while at < limit {
            if let Some(length) = quote_at(bytes, at) {
                let Some(second) = quote_at(bytes, at + length) else {
                    behind = at + length;
                    break;
                };
                at += length + second;
                continue;
            }
            match bytes[at] {
                b'\n' => self.line += 1,
                b'{' if filled && bytes.get(at + 1) == Some(&b'{') => at += 1,
                b'{' if filled => {
                    let (format, end) = hole(bytes, at, limit);
                    holes.push((at, format, end, self.line));
                    self.line += u32::try_from(memchr::memchr_iter(b'\n', &bytes[at..end]).count())
                        .unwrap_or(0);
                    at = end;
                }
                _ => {}
            }
            at += 1;
        }
        let end = behind.min(limit);
        self.push(Tok::Str, start, end, line);
        let last = self.line;
        for (open, format, close, line) in holes {
            self.line = line;
            self.push(Tok::Punct, open, open + 1, line);
            let mut inside = open + 1;
            while inside < format {
                inside = self.next(inside, format);
            }
            self.push(Tok::Punct, close, (close + 1).min(limit), line);
        }
        self.line = last;
        // `"a"c` is a character.
        let character = matches!(bytes.get(end), Some(b'c' | b'C'))
            && !filled
            && !bytes.get(end + 1).is_some_and(|&next| is_word(next));
        end + usize::from(character && end < limit)
    }

    /// `#If X Then`, `#Else`: only the first branch is read; `#Region` and the like say nothing.
    fn directive(&mut self, line: &str) {
        let line = line.trim_start().to_ascii_lowercase();
        if line.starts_with("if") {
            self.skip.push((true, true));
        } else if line.starts_with("else") {
            if let Some((read, done)) = self.skip.last_mut() {
                *read = !*done;
                *done = true;
            }
        } else if line
            .strip_prefix("end")
            .is_some_and(|rest| rest.trim_start().starts_with("if"))
        {
            self.skip.pop();
        }
    }
}

/// Where the value at `open` in a filled string ends: at its format (`{total:N2}`), and at the `}`
/// that closes it.
fn hole(bytes: &[u8], open: usize, limit: usize) -> (usize, usize) {
    let mut depth = 0_usize;
    let mut at = open;
    let mut format = None;
    // A value may go on in the next line; without its `}` it ends with the first one.
    let mut line = None;
    while at < limit {
        match bytes[at] {
            b'}' if format.is_some() => return (format.unwrap_or(at), at),
            _ if format.is_some() => {}
            b'(' | b'{' => depth += 1,
            b')' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (at, at);
                }
            }
            b':' if depth == 1 => format = Some(at),
            b'"' => {
                at += 1;
                while at < limit && bytes[at] != b'"' {
                    at += 1;
                }
            }
            b'\n' => line = line.or(Some(at)),
            _ => {}
        }
        at += 1;
    }
    let end = line.unwrap_or(limit.saturating_sub(1)).max(open);
    (format.unwrap_or(end).min(end), end)
}

/// The end of the XML literal at `start` and the places of the values in it, or `None` when no
/// complete element stands there.
fn xml(bytes: &[u8], start: usize, limit: usize) -> Option<(usize, Vec<(usize, usize)>)> {
    let find = |from: usize, sign: &[u8]| {
        memchr::memmem::find(bytes.get(from..limit)?, sign).map(|length| from + length)
    };
    let name_end = |from: usize| {
        (from..limit)
            .find(|&at| !is_word(bytes[at]) && !matches!(bytes[at], b'-' | b'.' | b':'))
            .unwrap_or(limit)
    };
    let mut open: Vec<&[u8]> = Vec::new();
    let mut values = Vec::new();
    let mut at = start;
    loop {
        // Between the elements only a value matters.
        at = find(at, b"<")?;
        let rest = &bytes[at..limit];
        let mut whole = true;
        if rest.starts_with(b"<!--") {
            at = find(at + 4, b"-->")? + 3;
        } else if rest.starts_with(b"<![CDATA[") {
            at = find(at + 9, b"]]>")? + 3;
        } else if rest.starts_with(b"<?") {
            // `<?xml version="1.0"?>` stands in front of its element.
            at = find(at + 2, b"?>")? + 2;
            whole = false;
        } else if rest.starts_with(b"<%=") {
            let end = find(at + 3, b"%>")?;
            values.push((at + 3, end));
            at = end + 2;
            whole = false;
        } else if rest.starts_with(b"</") {
            let end = name_end(at + 2);
            let close = &bytes[at + 2..end];
            let opened = open.pop()?;
            // `<<%= name %>>` ends with `</>`.
            if !close.is_empty() && close != opened {
                return None;
            }
            at = find(end, b">")? + 1;
        } else {
            let end = name_end(at + 1);
            if end == at + 1 && !bytes[end..limit].starts_with(b"<%=") {
                return None;
            }
            let name = &bytes[at + 1..end];
            at = end;
            loop {
                match *bytes[..limit].get(at)? {
                    b'>' => {
                        open.push(name);
                        at += 1;
                        break;
                    }
                    b'/' if bytes.get(at + 1) == Some(&b'>') => {
                        at += 2;
                        break;
                    }
                    b'<' if bytes[at..limit].starts_with(b"<%=") => {
                        let end = find(at + 3, b"%>")?;
                        values.push((at + 3, end));
                        at = end + 2;
                    }
                    quote @ (b'"' | b'\'') => {
                        at += 2 + memchr::memchr(quote, &bytes[at + 1..limit])?;
                    }
                    byte if is_word(byte)
                        || byte.is_ascii_whitespace()
                        || matches!(byte, b'=' | b'-' | b'.' | b':') =>
                    {
                        at += 1;
                    }
                    _ => return None,
                }
            }
        }
        if whole && open.is_empty() {
            return Some((at, values));
        }
    }
}

fn is_keyword(word: &str) -> bool {
    let mut lower = [0_u8; 16];
    let Some(lower) = lower.get_mut(..word.len()) else {
        return false;
    };
    lower.copy_from_slice(word.as_bytes());
    lower.make_ascii_lowercase();
    KEYWORDS
        .binary_search_by(|known| known.as_bytes().cmp(lower))
        .is_ok()
}

/// The length of a double quote at `at`; editors also write `\u{201c}` and `\u{201d}`.
fn quote_at(bytes: &[u8], at: usize) -> Option<usize> {
    match bytes.get(at)? {
        b'"' => Some(1),
        0xe2 if matches!(bytes.get(at + 1..at + 3), Some([0x80, 0x9c | 0x9d])) => Some(3),
        _ => None,
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

struct Def {
    name: String,
    kind: SymKind,
    parent: Option<usize>,
    start: usize,
    /// End of the declaration line.
    head: usize,
    end: usize,
    line: u32,
}

/// An open block and the word behind its `End`.
struct Block {
    word: &'static str,
    /// The symbol of a type or method; a property has none.
    symbol: Option<usize>,
    names: usize,
}

struct RawRef {
    kind: RefKind,
    name: crate::domain::name::Name,
    qualifier: Option<crate::domain::name::Name>,
    scope: Option<usize>,
    token: usize,
    arity: u8,
}

struct Reader<'t> {
    text: &'t str,
    path: &'t str,
    hooks: &'t Hooks,
    tokens: &'t [Token],
    docs: &'t FastMap<u32, &'t str>,
    /// Per opening bracket the index of its closing one, and the other way round.
    ends: Vec<usize>,
    defs: Vec<Def>,
    blocks: Vec<Block>,
    /// First token of the statement in work.
    statement_start: usize,
    /// The statement stands in a lambda of several lines.
    in_lambda: bool,
    /// The statement holds a query: `From row In rows`.
    in_query: bool,
    /// Receivers of the open `With` blocks.
    withs: Vec<String>,
    package: Vec<String>,
    refs: Vec<RawRef>,
    bindings: Vec<Binding>,
    fields: Vec<(usize, String, String)>,
    envs: Vec<EnvRead>,
    imports: Vec<facts::Import>,
    /// Names bound in the method in work, in lower case.
    locals: FastSet<String>,
    /// A bracket or block without its other end: some declarations may be read wrongly.
    broken: bool,
    /// Element type per lower-case name of a collection; empty where declarations disagree.
    elements: FastMap<String, String>,
}

impl<'t> Reader<'t> {
    fn at(&self, index: usize) -> &'t str {
        self.tokens
            .get(index)
            .map_or("", |token| &self.text[token.start..token.end])
    }

    fn kind(&self, index: usize) -> Tok {
        self.tokens
            .get(index)
            .map_or(Tok::Break, |token| token.kind)
    }

    fn is(&self, index: usize, word: &str) -> bool {
        self.at(index).eq_ignore_ascii_case(word)
            && !self.tokens.get(index).is_some_and(|token| token.escaped)
    }

    /// The word at `index` in lower case, empty for `[Next]`.
    fn keyword(&self, index: usize) -> String {
        if self.tokens.get(index).is_some_and(|token| token.escaped) {
            return String::new();
        }
        self.at(index).to_ascii_lowercase()
    }

    fn one_of(&self, index: usize, words: &[&str]) -> bool {
        self.kind(index) == Tok::Word && words.iter().any(|word| self.is(index, word))
    }

    /// A word that names something here: no keyword, unless a `.` stands in front.
    fn is_name(&self, index: usize) -> bool {
        self.kind(index) == Tok::Word
            && (index > 0 && self.at(index - 1) == "." || !self.tokens[index].keyword)
    }

    fn match_brackets(&self) -> Vec<usize> {
        let mut ends = vec![usize::MAX; self.tokens.len()];
        let mut open: Vec<usize> = Vec::new();
        for (index, token) in self.tokens.iter().enumerate() {
            if token.kind != Tok::Punct {
                continue;
            }
            match self.at(index) {
                "(" | "{" => open.push(index),
                ")" | "}" => {
                    if let Some(start) = open.pop() {
                        ends[start] = index;
                        ends[index] = start;
                    }
                }
                _ => {}
            }
        }
        ends
    }

    /// The bracket that belongs to the one at `index`.
    fn other(&self, index: usize) -> Option<usize> {
        self.ends
            .get(index)
            .copied()
            .filter(|&end| end != usize::MAX)
    }

    /// Index behind the type that starts at `index`: `a.List(Of Row)()`, `(Integer, Row)`.
    fn behind_type(&self, index: usize) -> usize {
        let mut at = index;
        if self.at(at) == "(" {
            at = self.other(at).map_or(at, |end| end + 1);
        } else {
            while self.kind(at) == Tok::Word {
                at += 1;
                if self.at(at) == "(" && self.is(at + 1, "of") {
                    at = self.other(at).map_or(at + 1, |end| end + 1);
                }
                if self.at(at) != "." {
                    break;
                }
                at += 1;
            }
        }
        while self.at(at) == "?"
            || self.at(at) == "("
                && self
                    .other(at)
                    .is_some_and(|end| (at + 1..end).all(|inner| self.at(inner) == ","))
        {
            at = if self.at(at) == "?" {
                at + 1
            } else {
                self.other(at).map_or(at + 1, |end| end + 1)
            };
        }
        at
    }

    /// The tokens `from..to` in the spelling of C#.
    fn spelled(&self, from: usize, to: usize) -> String {
        let mut out = String::new();
        let mut at = from;
        while at < to {
            if self.kind(at) == Tok::Break {
                at += 1;
                continue;
            }
            if self.at(at) == "("
                && self.is(at + 1, "of")
                && let Some(end) = self.other(at)
            {
                out.push('<');
                out.push_str(&self.spelled(at + 2, end));
                out.push('>');
                at = end + 1;
                continue;
            }
            // `Row()` is an array where a type stands; a call keeps its brackets.
            if self.one_of(at, &["ctype", "directcast", "trycast"])
                && let Some(end) = self.other(at + 1)
                && let Some(comma) = self.last_comma(at + 1, end)
            {
                out.push_str("((");
                out.push_str(&self.type_text(comma + 1, end));
                out.push(')');
                out.push_str(&self.spelled(at + 2, comma));
                out.push(')');
                at = end + 1;
                continue;
            }
            if self.kind(at) == Tok::Word {
                let word = match self.at(at) {
                    word if word.eq_ignore_ascii_case("me") => "this",
                    word if word.eq_ignore_ascii_case("new") => "new ",
                    word if word.eq_ignore_ascii_case("await") => "",
                    word if word.eq_ignore_ascii_case("byval") => "",
                    word => word,
                };
                if out.ends_with(|ch: char| ch.is_alphanumeric()) {
                    out.push(' ');
                }
                out.push_str(word);
            } else if self.at(at) == "," {
                out.push_str(", ");
            } else {
                out.push_str(self.at(at));
            }
            at += 1;
        }
        out
    }

    /// A type in the spelling of C#: `List<Row>`, `Row[]`.
    fn type_text(&self, from: usize, to: usize) -> String {
        let mut end = to;
        let mut arrays = 0;
        while end > from + 1 && self.at(end - 1) == ")" {
            match self.other(end - 1) {
                Some(open)
                    if open > from && (open + 1..end - 1).all(|inner| self.at(inner) == ",") =>
                {
                    end = open;
                    arrays += 1;
                }
                _ => break,
            }
        }
        let mut text = self.spelled(from, end);
        let lower = text.to_ascii_lowercase();
        let known = [
            ("string", "string"),
            ("integer", "int"),
            ("boolean", "bool"),
            ("object", "object"),
            ("long", "long"),
            ("double", "double"),
            ("single", "float"),
            ("short", "short"),
            ("byte", "byte"),
            ("char", "char"),
            ("decimal", "decimal"),
            ("date", "DateTime"),
        ];
        if let Some((_, name)) = known.iter().find(|(name, _)| *name == lower) {
            (*name).clone_into(&mut text);
        }
        text.push_str(&"[]".repeat(arrays));
        text
    }

    fn last_comma(&self, open: usize, close: usize) -> Option<usize> {
        let mut at = open + 1;
        let mut found = None;
        while at < close {
            match self.at(at) {
                "(" | "{" => at = self.other(at)?,
                "," => found = Some(at),
                _ => {}
            }
            at += 1;
        }
        found
    }

    /// The parts between the commas of a bracket.
    fn parts(&self, open: usize) -> Vec<(usize, usize)> {
        let Some(close) = self.other(open) else {
            return Vec::new();
        };
        let mut parts = Vec::new();
        let (mut at, mut start) = (open + 1, open + 1);
        while at < close {
            match self.at(at) {
                "(" | "{" => at = self.other(at).filter(|&end| end < close).unwrap_or(at),
                "," => {
                    parts.push((start, at));
                    start = at + 1;
                }
                _ => {}
            }
            at += 1;
        }
        if (start..close).any(|index| self.kind(index) != Tok::Break) || !parts.is_empty() {
            parts.push((start, close));
        }
        parts
    }

    fn arity(&self, open: usize) -> u8 {
        u8::try_from(self.parts(open).len()).unwrap_or(NO_ARITY - 1)
    }

    /// Element types by the declarations of the file: `rows As List(Of Row)`, `rows() As Row`.
    fn element_types(&self) -> FastMap<String, String> {
        let mut found: FastMap<String, String> = FastMap::default();
        for at in 1..self.tokens.len() {
            if !self.is(at, "as") || self.kind(at) != Tok::Word {
                continue;
            }
            let start = at + 1 + usize::from(self.is(at + 1, "new"));
            let end = self.behind_type(start);
            let mut name = at - 1;
            let mut array = false;
            if self.at(name) == ")"
                && let Some(open) = self.other(name)
                && open > 0
            {
                array = open + 1 == name;
                name = open - 1;
            }
            if self.kind(name) != Tok::Word || end <= start {
                continue;
            }
            let written = self.type_text(start, end);
            let element = if array {
                written
            } else if let Some(element) = written.strip_suffix("[]") {
                element.to_owned()
            } else {
                let Some((_, rest)) = written.split_once('<') else {
                    continue;
                };
                let inner = &rest[..rest.len() - 1];
                if inner.contains(',') {
                    continue;
                }
                inner.to_owned()
            };
            found
                .entry(self.at(name).to_ascii_lowercase())
                .and_modify(|known| {
                    if *known != element {
                        known.clear();
                    }
                })
                .or_insert(element);
        }
        found
    }

    /// Splits the tokens into statements. A line goes on inside of brackets and behind an
    /// operator; a lambda of several lines holds statements of its own.
    fn read(&mut self) {
        let mut start = 0;
        let mut depth = 0_usize;
        let mut outer: Vec<usize> = Vec::new();
        let mut at = 0;
        // Attributes on lines of their own belong to the declaration below.
        let mut attributes = None;
        while at < self.tokens.len() {
            self.in_lambda = !outer.is_empty();
            if self.kind(at) == Tok::Break {
                let last = at.checked_sub(1).filter(|&last| last >= start);
                let goes_on = depth > 0
                    || last.is_some_and(|last| {
                        self.one_of(last, CONTINUES) && self.at(last.wrapping_sub(1)) != "."
                            || self.kind(last) == Tok::Punct
                                && matches!(
                                    self.at(last),
                                    "," | "="
                                        | "+"
                                        | "-"
                                        | "*"
                                        | "/"
                                        | "&"
                                        | "<"
                                        | "."
                                        | "\\"
                                        | "^"
                                )
                            // `a > b`; behind an attribute the `>` ends the line.
                            || self.at(last) == ">" && self.at(start) != "<"
                            // `<Assembly: Guid("..")>`
                            || self.at(at) == ":"
                                && last > start
                                && self.at(last - 1) == "<"
                                && self.one_of(last, &["assembly", "module"])
                            || self.query_goes_on(start, last, at + 1)
                    });
                if goes_on && at + 1 < self.tokens.len() {
                    at += 1;
                    continue;
                }
                if at > start {
                    attributes = self.statement(start, at, attributes);
                }
                start = at + 1;
                at += 1;
                continue;
            }
            match self.at(at) {
                "(" | "{" => depth += 1,
                ")" | "}" => depth = depth.saturating_sub(1),
                _ if self.one_of(at, &["sub", "function"]) => {
                    let lambda = at > start
                        && self.at(at + 1) == "("
                        && !self.declares(start, at)
                        && !self.is(at - 1, "exit");
                    if lambda && let Some(close) = self.other(at + 1) {
                        let mut behind = close + 1;
                        if self.is(behind, "as") {
                            behind = self.behind_type(behind + 1);
                        }
                        self.lambda_parameters(at, start);
                        if self.kind(behind) == Tok::Break {
                            // The rest of the outer statement follows `End Sub`.
                            self.statement(start, behind, None);
                            outer.push(depth);
                            depth = 0;
                            start = behind + 1;
                            at = behind + 1;
                            continue;
                        }
                    }
                }
                _ if !outer.is_empty()
                    && at == start
                    && self.is(at, "end")
                    && self.one_of(at + 1, &["sub", "function"]) =>
                {
                    depth = outer.pop().unwrap_or(0);
                    at += 2;
                    start = at;
                    continue;
                }
                _ => {}
            }
            at += 1;
        }
    }

    /// Whether the query in the statement goes on behind the line that ends with `last`.
    fn query_goes_on(&self, start: usize, last: usize, next: usize) -> bool {
        let before = self.one_of(next, QUERY)
            && !self.one_of(next + 1, &["case", "error"])
            && !matches!(self.at(next + 1), "." | "=" | ":");
        let behind = self.one_of(last, QUERY) || self.is(last, "while");
        (before || behind) && self.holds_query(start, last + 1)
    }

    /// `From row In rows`, `Aggregate row In rows`
    fn holds_query(&self, start: usize, end: usize) -> bool {
        (start..end).any(|at| self.opens_query(at))
    }

    fn opens_query(&self, at: usize) -> bool {
        self.one_of(at, &["from", "aggregate"])
            && self.kind(at + 1) == Tok::Word
            && self.one_of(at + 2, &["in", "as"])
            && (at == 0 || self.at(at - 1) != ".")
    }

    /// Whether only modifiers and attributes stand between the start of the statement and `at`.
    fn declares(&self, start: usize, at: usize) -> bool {
        let from = self.behind_attributes(start);
        (from..at).all(|index| {
            self.one_of(index, MODIFIERS)
                || self.one_of(index, &["declare", "delegate", "end"])
                || self.one_of(index, &["auto", "ansi", "unicode"])
        })
    }

    fn behind_attributes(&self, start: usize) -> usize {
        let mut at = start;
        while self.at(at) == "<" {
            let mut end = at + 1;
            while end < self.tokens.len() && self.at(end) != ">" {
                end = match self.at(end) {
                    "(" | "{" => self.other(end).map_or(end + 1, |close| close + 1),
                    _ => end + 1,
                };
            }
            at = end + 1;
            while self.kind(at) == Tok::Break && at < self.tokens.len() && self.at(at + 1) == "<" {
                at += 1;
            }
        }
        at
    }

    fn scope(&self) -> Option<usize> {
        self.blocks.iter().rev().find_map(|block| block.symbol)
    }

    fn type_scope(&self) -> Option<usize> {
        self.blocks
            .iter()
            .rev()
            .filter_map(|block| block.symbol)
            .find(|&symbol| self.defs[symbol].kind.is_type())
    }

    fn in_body(&self) -> bool {
        self.blocks.last().is_some_and(|block| {
            matches!(
                block.word,
                "sub" | "function" | "operator" | "property" | "event"
            )
        })
    }

    /// Reads one statement; returns the first token of attributes that wait for a declaration.
    fn statement(&mut self, start: usize, end: usize, waiting: Option<usize>) -> Option<usize> {
        let first = self.behind_attributes(start);
        let begin = waiting.unwrap_or(start);
        self.statement_start = start;
        self.in_query = self.holds_query(start, end);
        // `Failed:` is the target of a jump.
        if end == start + 1
            && (self.in_body() || self.in_lambda)
            && self.at(end) == ":"
            && self.kind(start) == Tok::Word
            && (start == 0 || self.at(start - 1) != ":")
            && !self.tokens[start].keyword
        {
            return None;
        }
        self.attributes(start, first.min(end));
        if first >= end {
            return Some(begin);
        }
        let mut at = first;
        while at < end && self.one_of(at, MODIFIERS) {
            at += 1;
        }
        let word = self.keyword(at);
        if word == "end" && at == first {
            self.close(at, end);
            return None;
        }
        if self.in_lambda {
            self.body(first, end);
            return None;
        }
        match word.as_str() {
            "namespace" if at == first => {
                self.package.push(self.spelled(at + 1, end));
                self.open("namespace", None);
            }
            "imports" if at == first => {
                let line = self.tokens[at].line;
                let written = self.spelled(at + 1, end);
                self.imports
                    .extend(using_import(&format!("using {written}"), line, false));
            }
            "class" | "module" | "structure" | "interface" | "enum"
                if self.kind(at + 1) == Tok::Word && at + 1 < end =>
            {
                self.leave_methods();
                let (word, kind) = match word.as_str() {
                    "class" => ("class", SymKind::Class),
                    "module" => ("module", SymKind::Class),
                    "structure" => ("structure", SymKind::Struct),
                    "interface" => ("interface", SymKind::Iface),
                    _ => ("enum", SymKind::Enum),
                };
                let symbol = self.define(at + 1, kind, begin, end);
                self.types_in(at + 2, end);
                self.open(word, Some(symbol));
            }
            "inherits" | "implements" if at == first => {
                let kind = if word == "inherits" {
                    RefKind::Inherit
                } else {
                    RefKind::Implement
                };
                self.parents(at + 1, end, kind);
            }
            "sub" | "function" | "operator" => {
                self.method(at, begin, end, &word);
            }
            "declare" => {
                if let Some(at) = (at..end).find(|&at| self.one_of(at, &["sub", "function"])) {
                    self.define(at + 1, SymKind::Method, begin, end);
                    self.signature(at + 1, end, self.defs.len() - 1);
                }
            }
            "delegate" if self.one_of(at + 1, &["sub", "function"]) => {
                let symbol = self.define(at + 2, SymKind::Alias, begin, end);
                self.signature(at + 2, end, symbol);
            }
            "property" if self.kind(at + 1) == Tok::Word => {
                self.property(at + 1, end);
            }
            "event" if self.kind(at + 1) == Tok::Word => {
                self.member_types(at + 1, end);
                if (first..at).any(|index| self.is(index, "custom")) {
                    self.open("event", None);
                }
            }
            "const" if !self.in_body() => self.names(at + 1, begin, end, true),
            // `Private Set(value As Row)`
            "set" if self.in_body() => self.body(at, end),
            _ if self.in_body() => self.body(first, end),
            _ => match self.type_scope() {
                Some(owner) if self.defs[owner].kind == SymKind::Enum => {
                    self.define(first, SymKind::Const, begin, end);
                    self.expression(first + 1, end);
                }
                Some(_) if at > first || self.is(at + 1, "as") => {
                    self.names(at, begin, end, false);
                }
                // A file cut in the middle: the statements still call something.
                _ => self.body(first, end),
            },
        }
        None
    }

    fn open(&mut self, word: &'static str, symbol: Option<usize>) {
        let names = self.withs.len();
        self.blocks.push(Block {
            word,
            symbol,
            names,
        });
    }

    /// `End Sub`, `End Class`: closes the block and those inside that never ended.
    fn close(&mut self, at: usize, end: usize) {
        let word = self.keyword(at + 1);
        if word == "with" {
            self.withs.pop();
            return;
        }
        let Some(index) = self.blocks.iter().rposition(|block| block.word == word) else {
            self.broken |= matches!(
                word.as_str(),
                "class"
                    | "module"
                    | "structure"
                    | "interface"
                    | "enum"
                    | "sub"
                    | "function"
                    | "property"
                    | "namespace"
            );
            return;
        };
        self.broken |= index + 1 != self.blocks.len();
        // A lost `End Sub` never swallows the class around it.
        let last = self.tokens[end - 1].end;
        while self.blocks.len() > index {
            if let Some(block) = self.blocks.pop() {
                self.withs.truncate(block.names);
                if let Some(symbol) = block.symbol {
                    self.defs[symbol].end = last;
                }
                if block.word == "namespace" {
                    self.package.pop();
                }
            }
        }
        if !self.in_body() {
            self.locals.clear();
        }
    }

    /// A type inside of a method: the end of the method was lost.
    fn leave_methods(&mut self) {
        while self.in_body() {
            self.broken = true;
            self.blocks.pop();
        }
    }

    fn define(&mut self, name: usize, kind: SymKind, start: usize, end: usize) -> usize {
        let first = &self.tokens[self.behind_attributes(start).min(name)];
        let line = self.tokens[start].line.min(first.line);
        let written = self.at(name);
        let parent = self.scope();
        // A constructor has the name of its class, as in C#.
        let name = match (written.eq_ignore_ascii_case("new"), parent) {
            (true, Some(parent)) if kind == SymKind::Method => self.defs[parent].name.clone(),
            _ => written.to_owned(),
        };
        let last = self.tokens[end - 1].end;
        self.defs.push(Def {
            name,
            kind,
            parent,
            start: self.tokens[start].start,
            head: last,
            end: last,
            line,
        });
        self.defs.len() - 1
    }

    fn attributes(&mut self, start: usize, end: usize) {
        let mut at = start;
        while at < end {
            if self.at(at) == "<" || self.at(at) == "," {
                // `<Assembly: Guid("...")>`
                let mut name = at + 1;
                if self.kind(name + 1) == Tok::Break {
                    name += 2;
                }
                while self.at(name + 1) == "." {
                    name += 2;
                }
                if name < end && self.is_name(name) {
                    self.reference(RefKind::Type, name, None, NO_ARITY);
                }
            } else if self.at(at) == "("
                && let Some(close) = self.other(at)
            {
                self.expression(at + 1, close.min(end));
                at = close;
            }
            at += 1;
        }
    }

    fn method(&mut self, at: usize, begin: usize, end: usize, word: &str) {
        let name = at + 1;
        if name >= end || word != "operator" && self.kind(name) != Tok::Word {
            return;
        }
        self.leave_methods();
        self.locals.clear();
        if word == "operator" {
            // `Operator +`: nothing calls it by a name.
            self.open("operator", None);
            self.types_in(name + 1, end);
            return;
        }
        let symbol = self.define(name, SymKind::Method, begin, end);
        let bodiless = self
            .type_scope()
            .is_some_and(|owner| self.defs[owner].kind == SymKind::Iface)
            || (begin..at).any(|index| self.is(index, "mustoverride"));
        let block = if word == "sub" { "sub" } else { "function" };
        self.open(block, Some(symbol));
        self.signature(name, end, symbol);
        if bodiless {
            self.blocks.pop();
        }
    }

    /// Parameters, result and the `Handles` clause behind the name of a method.
    fn signature(&mut self, name: usize, end: usize, symbol: usize) {
        let mut at = name + 1;
        if self.at(at) == "(" && self.is(at + 1, "of") {
            at = self.other(at).map_or(end, |close| close + 1);
        }
        if self.at(at) == "(" {
            for (from, to) in self.parts(at) {
                self.parameter(from, to, Some(symbol));
            }
            at = self.other(at).map_or(end, |close| close + 1);
        }
        if self.is(at, "as") {
            let behind = self.behind_type(at + 1).min(end);
            self.types_in(at + 1, behind);
            let result = engine::result_type(self.path, &self.type_text(at + 1, behind));
            if !result.is_empty() {
                self.bindings.push(Binding {
                    scope: u32::try_from(symbol).ok(),
                    name: String::new().into(),
                    type_name: result.into(),
                    line: self.defs[symbol].line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: true,
                });
            }
            at = behind;
        }
        // `Implements IRow.Load`, `Handles timer.Tick`
        if self.one_of(at, &["implements", "handles"]) {
            self.expression(at + 1, end);
        }
    }

    fn parameter(&mut self, from: usize, to: usize, symbol: Option<usize>) {
        let mut at = self.behind_attributes(from);
        self.attributes(from, at.min(to));
        while self.one_of(at, &["optional", "byval", "byref", "paramarray"]) {
            at += 1;
        }
        if at >= to || self.kind(at) != Tok::Word {
            return;
        }
        let name = at;
        self.locals.insert(self.at(name).to_ascii_lowercase());
        at += 1;
        if self.at(at) == "(" {
            at = self.other(at).map_or(to, |close| close + 1);
        }
        if self.is(at, "as") {
            let behind = self.behind_type(at + 1).min(to);
            self.types_in(at + 1, behind);
            let written = self.type_text(at + 1, behind);
            self.bind(name, &written, true, symbol);
            at = behind;
        }
        if self.at(at) == "=" {
            self.expression(at + 1, to);
        }
    }

    fn property(&mut self, name: usize, end: usize) {
        self.member_types(name, end);
        // `Get` or `Set` below opens a block; an automatic property ends with its line.
        let mut below = end + 1;
        while self.kind(below) == Tok::Break && below < self.tokens.len() {
            below += 1;
        }
        below = self.behind_attributes(below);
        while self.one_of(below, MODIFIERS) {
            below += 1;
        }
        if self.one_of(below, &["get", "set"]) && self.at(below + 1) != "." {
            self.locals.clear();
            self.open("property", None);
        }
    }

    /// Name and type of a property or event, a field of its class.
    fn member_types(&mut self, name: usize, end: usize) {
        let mut at = name + 1;
        if self.at(at) == "(" {
            at = self.other(at).map_or(end, |close| close + 1);
        }
        let mut written = String::new();
        if self.is(at, "as") {
            let made = self.is(at + 1, "new");
            let start = at + 1 + usize::from(made);
            let behind = self.behind_type(start).min(end);
            written = self.type_text(start, behind);
            if made {
                self.expression(at + 1, end);
            } else {
                self.types_in(start, behind);
            }
            at = behind;
        }
        if let Some(owner) = self.type_scope() {
            self.fields.push((owner, self.at(name).to_owned(), written));
        }
        if self.at(at) == "=" || self.is(at, "implements") {
            self.expression(at + 1, end);
        }
    }

    /// `a, b As Row = x`, `c As New Row(1)`: constants or fields of a type.
    fn names(&mut self, start: usize, begin: usize, end: usize, constant: bool) {
        let mut at = start;
        let mut waiting: Vec<usize> = Vec::new();
        while at < end {
            if self.kind(at) != Tok::Word {
                return;
            }
            let name = at;
            at += 1;
            let mut array = false;
            if self.at(at) == "(" {
                array = true;
                at = self.other(at).map_or(end, |close| close + 1);
            }
            if self.at(at) == "?" {
                at += 1;
            }
            let mut written = String::new();
            let mut typed = false;
            if self.is(at, "as") {
                typed = true;
                let made = self.is(at + 1, "new");
                let from = at + 1 + usize::from(made);
                let behind = self.behind_type(from).min(end);
                written = self.type_text(from, behind);
                if made {
                    at = self.value_end(at + 1, end);
                    self.expression(from - 1, at);
                } else {
                    self.types_in(from, behind);
                    at = behind;
                }
            }
            if self.at(at) == "=" {
                let behind = self.value_end(at + 1, end);
                if constant {
                    let symbol = self.define(name, SymKind::Const, begin, end);
                    self.open("const", Some(symbol));
                }
                self.expression(at + 1, behind);
                if constant {
                    self.blocks.pop();
                } else if !typed {
                    written = self
                        .value(at + 1, behind)
                        .map_or_else(String::new, |(name, _)| name);
                }
                at = behind;
            } else if constant {
                self.define(name, SymKind::Const, begin, end);
            }
            if array && !written.is_empty() {
                written.push_str("[]");
            }
            waiting.push(name);
            if typed || self.at(at) != "," {
                if let Some(owner) = self.type_scope().filter(|_| !constant) {
                    for name in waiting.drain(..) {
                        self.fields
                            .push((owner, self.at(name).to_owned(), written.clone()));
                    }
                }
                waiting.clear();
            }
            if self.at(at) != "," {
                return;
            }
            at += 1;
        }
    }

    /// The next `,` outside brackets.
    fn value_end(&self, from: usize, end: usize) -> usize {
        let mut at = from;
        while at < end {
            match self.at(at) {
                "(" | "{" => at = self.other(at).unwrap_or(at),
                "," => return at,
                _ => {}
            }
            at += 1;
        }
        end
    }

    /// One statement of a method.
    fn body(&mut self, start: usize, end: usize) {
        let word = self.keyword(start);
        match word.as_str() {
            "dim" | "static" | "using" | "const" => {
                self.variables(start + 1, end);
                return;
            }
            "with" => {
                let receiver = self.spelled(start + 1, end);
                self.expression(start + 1, end);
                self.withs.push(receiver);
                return;
            }
            "for" => {
                self.for_loop(start + 1, end);
                return;
            }
            "catch" if self.kind(start + 1) == Tok::Word && self.is(start + 2, "as") => {
                let behind = self.behind_type(start + 3).min(end);
                self.types_in(start + 3, behind);
                let written = self.type_text(start + 3, behind);
                self.bind(start + 1, &written, true, self.scope());
                self.expression(behind, end);
                return;
            }
            "exit" | "continue" | "goto" | "option" | "next" | "on" | "resume" => return,
            // `Set(value As Row)` of a property
            "set" if self.at(start + 1) == "(" => {
                for (from, to) in self.parts(start + 1) {
                    self.parameter(from, to, self.scope());
                }
                return;
            }
            _ => {}
        }
        self.expression(start, end);
        if self.one_of(start, &["if", "else", "elseif"]) {
            self.branches(start, end);
            return;
        }
        // `Refresh` and `Await store.Load` call without brackets.
        let mut from = start;
        while self.one_of(from, &["await", "call", "then", "else"]) {
            from += 1;
        }
        if from > start || self.is_name(from) || self.one_of(from, &["me", "mybase"]) {
            self.bare_call(from, end);
        }
    }

    /// `If a Then Refresh Else store.Load`
    fn branches(&mut self, start: usize, end: usize) {
        let mut from = None;
        let mut at = start;
        while at < end {
            if matches!(self.at(at), "(" | "{") {
                at = self.other(at).unwrap_or(at);
            } else if self.one_of(at, &["then", "else"]) {
                if let Some(from) = from {
                    self.bare_call(from, at);
                }
                from = Some(at + 1 + usize::from(self.one_of(at + 1, &["await", "call"])));
            }
            at += 1;
        }
        if let Some(from) = from.filter(|&from| from < end) {
            self.bare_call(from, end);
        }
    }

    /// The statement `a.b.Load`, a call without brackets.
    fn bare_call(&mut self, from: usize, end: usize) {
        let mut at = from;
        loop {
            if self.kind(at) != Tok::Word {
                return;
            }
            at += 1;
            if at >= end {
                break;
            }
            if self.at(at) == "(" {
                at = self.other(at).map_or(end, |close| close + 1);
            }
            if self.at(at) == "?" {
                at += 1;
            }
            if self.at(at) != "." || at + 1 >= end {
                return;
            }
            at += 1;
        }
        let name = at - 1;
        self.refs
            .retain(|reference| reference.token != name || reference.kind != RefKind::Value);
        if self.is_name(name) {
            let qualifier = (name > from && self.at(name - 1) == ".")
                .then(|| self.qualifier(name - 1))
                .flatten();
            self.reference(RefKind::Call, name, qualifier, 0);
        }
    }

    /// `Dim a As Row, b = store.Load()`
    fn variables(&mut self, start: usize, end: usize) {
        let mut at = start;
        let mut waiting: Vec<usize> = Vec::new();
        while at < end {
            if self.kind(at) != Tok::Word {
                // `Using stream` or a pattern: only an expression.
                self.expression(at, end);
                return;
            }
            let name = at;
            let mut behind = at + 1;
            let mut array = false;
            if self.at(behind) == "(" {
                array = true;
                behind = self.other(behind).map_or(end, |close| close + 1);
            }
            if self.at(behind) == "?" {
                behind += 1;
            }
            if behind < end && !matches!(self.at(behind), "," | "=") && !self.is(behind, "as") {
                self.expression(at, end);
                return;
            }
            at = behind;
            self.locals.insert(self.at(name).to_ascii_lowercase());
            waiting.push(name);
            if self.is(at, "as") {
                let made = self.is(at + 1, "new");
                let from = at + 1 + usize::from(made);
                let behind = self.behind_type(from).min(end);
                let mut written = self.type_text(from, behind);
                if array {
                    written.push_str("[]");
                }
                if made {
                    at = self.value_end(at + 1, end);
                    self.expression(from - 1, at);
                } else {
                    self.types_in(from, behind);
                    at = behind;
                }
                for name in std::mem::take(&mut waiting) {
                    self.bind(name, &written, true, self.scope());
                }
            }
            if self.at(at) == "=" {
                let behind = self.value_end(at + 1, end);
                self.expression(at + 1, behind);
                if !waiting.is_empty()
                    && let Some((written, declared)) = self.value(at + 1, behind)
                {
                    self.bind(name, &written, declared, self.scope());
                }
                at = behind;
                waiting.clear();
            }
            if self.at(at) != "," {
                return;
            }
            at += 1;
        }
    }

    /// `For Each row As Row In rows`, `For i = 0 To n`
    fn for_loop(&mut self, start: usize, end: usize) {
        let each = self.is(start, "each");
        let name = start + usize::from(each);
        if self.kind(name) != Tok::Word {
            self.expression(start, end);
            return;
        }
        let mut at = name + 1;
        let mut typed = None;
        if self.is(at, "as") {
            let behind = self.behind_type(at + 1).min(end);
            self.types_in(at + 1, behind);
            typed = Some(self.type_text(at + 1, behind));
            at = behind;
        }
        self.locals.insert(self.at(name).to_ascii_lowercase());
        if let Some(written) = typed {
            self.bind(name, &written, true, self.scope());
        } else if each {
            let element = self
                .collection(at + 1, end)
                .and_then(|name| self.elements.get(&name))
                .filter(|element| !element.is_empty())
                .cloned();
            match element {
                Some(element) => self.bind(name, &element, false, self.scope()),
                None => self.bind(name, facts::PATTERN_BINDING, false, self.scope()),
            }
        }
        self.expression(at, end);
    }

    /// The last name of a path of names and calls, in lower case.
    fn collection(&self, start: usize, end: usize) -> Option<String> {
        let mut at = start + usize::from(self.is(start, "await"));
        loop {
            if self.kind(at) != Tok::Word {
                return None;
            }
            let name = at;
            at += 1;
            if self.at(at) == "(" {
                at = self.other(at)? + 1;
            }
            if at >= end {
                return Some(self.at(name).to_ascii_lowercase());
            }
            if self.at(at) != "." {
                return None;
            }
            at += 1;
        }
    }

    /// The type of a value, or the call that gives it; and whether the text states the type.
    fn value(&self, start: usize, end: usize) -> Option<(String, bool)> {
        let start = start + usize::from(self.is(start, "await"));
        if self.is(start, "new") && self.kind(start + 1) == Tok::Word {
            let behind = self.behind_type(start + 1);
            let after = if self.at(behind) == "(" {
                self.other(behind)? + 1
            } else {
                behind
            };
            if after >= end || self.one_of(after, &["with", "from"]) {
                return Some((self.type_text(start + 1, behind), true));
            }
        }
        if self.one_of(start, &["ctype", "directcast", "trycast"])
            && let Some(close) = self.other(start + 1)
            && close + 1 == end
        {
            let comma = self.last_comma(start + 1, close)?;
            return Some((self.type_text(comma + 1, close), true));
        }
        let mut path = String::new();
        let mut at = start;
        let mut stated;
        let mut before = String::new();
        if self.is(at, "new") {
            path.push_str("new ");
            at += 1;
        }
        loop {
            if self.kind(at) != Tok::Word {
                return None;
            }
            let name = self.at(at);
            stated = None;
            path.push_str(if self.is(at, "me") { "this" } else { name });
            at += 1;
            let mut call = false;
            if self.at(at) == "(" && self.is(at + 1, "of") {
                let close = self.other(at)?;
                if gives_its_type(name) && self.parts(at).len() == 1 {
                    stated = Some(self.type_text(at + 2, close));
                }
                call = true;
                at = close + 1;
            }
            if self.at(at) == "(" {
                call = true;
                at = self.other(at)? + 1;
            }
            if call {
                path.push_str("()");
            }
            if self.at(at) == "?" {
                at += 1;
            }
            if at >= end {
                if let Some(stated) = stated {
                    return Some((stated, false));
                }
                let first = matches!(
                    name,
                    "First"
                        | "FirstOrDefault"
                        | "Single"
                        | "SingleOrDefault"
                        | "Last"
                        | "LastOrDefault"
                        | "Find"
                        | "ElementAt"
                );
                if first
                    && let Some(element) = self
                        .elements
                        .get(&before.to_ascii_lowercase())
                        .filter(|element| !element.is_empty())
                {
                    return Some((element.clone(), false));
                }
                if call {
                    return Some((path, false));
                }
                return path
                    .contains('.')
                    .then(|| (format!("{}{path}", facts::TYPEOF_PREFIX), false));
            }
            if self.at(at) != "." {
                return None;
            }
            path.push('.');
            name.clone_into(&mut before);
            at += 1;
        }
    }

    fn bind(&mut self, name: usize, written: &str, declared: bool, scope: Option<usize>) {
        let type_name = if written.ends_with("()")
            || written.starts_with(facts::TYPEOF_PREFIX)
            || written.starts_with(facts::CHAIN_QUALIFIER_PREFIX)
            || written == facts::PATTERN_BINDING
        {
            written.to_owned()
        } else {
            engine::type_name(written)
        };
        if type_name.is_empty() {
            return;
        }
        let token = self.tokens[name];
        self.bindings.push(Binding {
            scope: scope.and_then(|scope| u32::try_from(scope).ok()),
            name: self.at(name).into(),
            type_name: type_name.into(),
            line: token.line,
            visibility: None,
            value_byte: u32::try_from(token.start).unwrap_or(NO_BYTE),
            declared,
        });
    }

    /// `services.AddStore(Sub(options) options.Use())`: the callee tells the type of `options`.
    fn lambda_parameters(&mut self, at: usize, statement: usize) {
        let parts = self.parts(at + 1);
        let mut call = None;
        let (mut index, mut argument) = (at, 0_usize);
        while index > statement {
            index -= 1;
            match self.at(index) {
                ")" | "}" => match self.other(index) {
                    Some(open) if open >= statement => index = open,
                    _ => break,
                },
                "," => argument += 1,
                "(" => {
                    call = Some(index);
                    break;
                }
                "{" => break,
                _ => {}
            }
        }
        let callee = call
            .filter(|&open| open > 0 && self.is_name(open - 1))
            .map(|open| {
                let name = self.at(open - 1);
                match (open > 1 && self.at(open - 2) == ".")
                    .then(|| self.qualifier(open - 2))
                    .flatten()
                {
                    Some(receiver) => format!("{receiver}.{name}"),
                    None => name.to_owned(),
                }
            })
            .map(|callee| without_arguments(&callee));
        for (position, (from, to)) in parts.into_iter().enumerate() {
            if self.kind(from) != Tok::Word {
                continue;
            }
            self.locals.insert(self.at(from).to_ascii_lowercase());
            if self.is(from + 1, "as") {
                let written = self.type_text(from + 2, to);
                self.bind(from, &written, true, self.scope());
            } else if let Some(callee) = &callee {
                let steps = callee.replace('.', ",");
                let chain = format!(
                    "{}{steps},{}{argument}x{position}",
                    facts::CHAIN_QUALIFIER_PREFIX,
                    facts::STEP_CLOSURE_PARAMETER
                );
                self.bind(from, &chain, false, self.scope());
            }
        }
    }

    /// `Inherits a.Base(Of T), IRow`
    fn parents(&mut self, start: usize, end: usize, kind: RefKind) {
        let mut at = start;
        while at < end {
            let behind = self.behind_type(at).min(end);
            if behind <= at {
                return;
            }
            let mut name = at;
            for index in at..behind {
                if self.at(index) == "(" {
                    self.types_in(index, behind);
                    break;
                }
                if self.kind(index) == Tok::Word {
                    name = index;
                }
            }
            self.reference(kind, name, None, NO_ARITY);
            at = behind + 1;
        }
    }

    /// The names of all types in `from..to`.
    fn types_in(&mut self, from: usize, to: usize) {
        for at in from..to {
            if self.is_name(at)
                && self.at(at + 1) != "."
                && !self.is(at + 1, "as")
                && !self.one_of(at, &["class", "structure"])
            {
                let qualifier = (at > from && self.at(at - 1) == ".")
                    .then(|| self.qualifier(at - 1))
                    .flatten();
                self.reference(RefKind::Type, at, qualifier, NO_ARITY);
            }
        }
    }

    /// The receiver in front of the `.` at `dot`, in the spelling of C#.
    fn qualifier(&self, dot: usize) -> Option<String> {
        let mut start = dot;
        // `New Row With {.Name = .Id}` speaks of the new row, not of a `With` block around it.
        if self.leads(dot) && self.initializes(dot) {
            return None;
        }
        loop {
            let mut at = start.checked_sub(1)?;
            if self.at(at) == "?" || self.at(at) == "!" {
                at = at.checked_sub(1)?;
            }
            // `rows(0)`, `Load(Of Row)(1)`, `CType(x, Row)`, `(a + b)`
            while self.at(at) == ")" || self.at(at) == "}" {
                let open = self.other(at)?;
                match open.checked_sub(1) {
                    Some(before)
                        if matches!(self.at(before), ")")
                            || self.kind(before) == Tok::Word
                                && (self.is_name(before)
                                    || self
                                        .one_of(before, &["ctype", "directcast", "trycast"])) =>
                    {
                        at = before;
                    }
                    _ => {
                        at = open;
                        break;
                    }
                }
            }
            if matches!(self.kind(at), Tok::Number | Tok::Xml) {
                return None;
            }
            let literal = self.kind(at) == Tok::Str;
            if !literal && self.kind(at) != Tok::Word && self.at(at) != "(" {
                // `.Name = 1` inside of `With row`
                return (start == dot).then(|| self.withs.last().cloned()).flatten();
            }
            if self.kind(at) == Tok::Word
                && start == dot
                && !self.is_name(at)
                && !self.one_of(
                    at,
                    &["me", "mybase", "myclass", "ctype", "directcast", "trycast"],
                )
            {
                return self.withs.last().cloned();
            }
            start = at;
            if self.at(at.wrapping_sub(1)) != "." || at == 0 {
                break;
            }
            start = at - 1;
        }
        // `New Row(1).Name`
        let mut from = start;
        let mut first = start;
        while first > 0 && self.at(first - 1) == "." {
            first -= 1;
        }
        if first > 0 && self.is(first - 1, "new") && self.kind(first) == Tok::Word {
            from = first - 1;
        }
        // `GetService(Of Row)` calls without brackets.
        let text = self.spelled(from, dot).replace("?.", ".");
        let mut text = text.trim_end_matches(['?', '!']).replace(">.", ">().");
        if text.ends_with('>') {
            text.push_str("()");
        }
        // A leading `.` goes on from the object of the `With` block.
        if self.at(from) == "." {
            return Some(format!("{}{text}", self.withs.last()?));
        }
        (!text.is_empty()).then(|| facts::clip_receiver(&text, facts::QUALIFIER_TEXT_BUDGET))
    }

    /// Whether nothing stands in front of the `.`.
    fn leads(&self, dot: usize) -> bool {
        dot.checked_sub(1)
            .is_none_or(|before| match self.kind(before) {
                Tok::Break => true,
                Tok::Punct => !matches!(self.at(before), ")" | "}" | "?" | "." | "!"),
                Tok::Word => self.tokens[before].keyword || self.is(before, "key"),
                _ => false,
            })
    }

    /// Whether the place stands in the braces behind `With`.
    fn initializes(&self, place: usize) -> bool {
        let mut at = place;
        while at > self.statement_start {
            at -= 1;
            match self.at(at) {
                ")" | "}" => match self.other(at) {
                    Some(open) if open >= self.statement_start => at = open,
                    _ => return false,
                },
                "{" if at > 0 && self.is(at - 1, "with") => return true,
                _ => {}
            }
        }
        false
    }

    fn reference(&mut self, kind: RefKind, token: usize, qualifier: Option<String>, arity: u8) {
        self.refs.push(RawRef {
            kind,
            name: self.at(token).into(),
            qualifier: qualifier.map(Into::into),
            scope: self.scope(),
            token,
            arity,
        });
    }

    /// Calls, new objects, types and values between `from` and `to`.
    fn expression(&mut self, from: usize, to: usize) {
        let mut at = from;
        while at < to {
            if self.kind(at) != Tok::Word {
                at += 1;
                continue;
            }
            let member = at > 0 && self.at(at - 1) == ".";
            if !member {
                if self.is(at, "new") && self.kind(at + 1) == Tok::Word && !self.is(at + 1, "with")
                {
                    at = self.new_object(at + 1);
                    continue;
                }
                if self.is(at, "as") || self.is(at, "of") {
                    let behind = self.behind_type(at + 1).min(to);
                    self.types_in(at + 1, behind);
                    at = behind.max(at + 1);
                    continue;
                }
                if self.is(at, "gettype")
                    && self.at(at + 1) == "("
                    && let Some(close) = self.other(at + 1)
                {
                    self.types_in(at + 2, close);
                    at = close + 1;
                    continue;
                }
                if self.one_of(at, &["ctype", "directcast", "trycast"])
                    && let Some(close) = self.other(at + 1)
                    && let Some(comma) = self.last_comma(at + 1, close)
                {
                    self.expression(at + 2, comma);
                    self.types_in(comma + 1, close);
                    at = close + 1;
                    continue;
                }
                // `rows!Name` reads a value by its text.
                if at > 0 && self.at(at - 1) == "!" {
                    at += 1;
                    continue;
                }
                // `From {1, 2}`, `New With {Key .Id = 1}`
                if self.is(at, "from") && self.at(at + 1) == "{"
                    || self.is(at, "key") && self.at(at + 1) == "."
                {
                    at += 1;
                    continue;
                }
                if self.in_query && self.one_of(at, QUERY) {
                    let named = self.kind(at + 1) == Tok::Word;
                    let names = named
                        && if self.is(at, "into") {
                            // `Into rows = Group`, not `Into Count()`
                            self.at(at + 2) != "("
                        } else {
                            self.one_of(at, &["from", "aggregate", "join", "let"])
                                && (self.one_of(at + 2, &["in", "as"]) || self.at(at + 2) == "=")
                        };
                    if names {
                        self.locals.insert(self.at(at + 1).to_ascii_lowercase());
                    }
                    if names || !matches!(self.at(at + 1), "." | "=" | ",") {
                        at += 1;
                        continue;
                    }
                }
                // `TypeOf x Is Row`
                if self.one_of(at, &["is", "isnot"]) && self.typed_test(from, at) {
                    let behind = self.behind_type(at + 1).min(to);
                    self.types_in(at + 1, behind);
                    at = behind.max(at + 1);
                    continue;
                }
                if self.tokens[at].keyword {
                    at += 1;
                    continue;
                }
            }
            let mut open = at + 1;
            let mut call = false;
            if self.at(open) == "("
                && self.is(open + 1, "of")
                && let Some(close) = self.other(open)
            {
                self.types_in(open + 2, close);
                call = true;
                open = close + 1;
            }
            // `name:=value` of an argument
            if self.at(at + 1) == ":" && self.at(at + 2) == "=" {
                at += 3;
                continue;
            }
            let arity = if self.at(open) == "(" {
                call = true;
                self.arity(open)
            } else {
                0
            };
            let qualifier = if member { self.qualifier(at - 1) } else { None };
            let local = !member && self.locals.contains(&self.at(at).to_ascii_lowercase());
            if member && qualifier.is_none() || local {
                at += 1;
                continue;
            }
            if call {
                self.environment(at, open);
                self.reference(RefKind::Call, at, qualifier, arity);
            } else if !member
                || qualifier.as_deref().is_some_and(|qualifier| {
                    qualifier
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
                })
            {
                self.reference(RefKind::Value, at, qualifier, NO_ARITY);
            }
            at += 1;
        }
    }

    fn typed_test(&self, from: usize, at: usize) -> bool {
        (from..at)
            .rev()
            .take(16)
            .any(|index| self.is(index, "typeof"))
    }

    /// `New a.Row(Of T)(1)`; returns the index of its arguments.
    fn new_object(&mut self, start: usize) -> usize {
        let mut name = start;
        while self.at(name + 1) == "." && self.kind(name + 2) == Tok::Word {
            name += 2;
        }
        let mut open = name + 1;
        if self.at(open) == "("
            && self.is(open + 1, "of")
            && let Some(close) = self.other(open)
        {
            self.types_in(open + 2, close);
            open = close + 1;
        }
        let arity = if self.at(open) == "(" {
            self.arity(open)
        } else {
            0
        };
        let qualifier = if name > start {
            self.spelled(start, name - 1)
        } else {
            facts::CONSTRUCTED.to_owned()
        };
        if self.is_name(name) {
            self.reference(RefKind::Call, name, Some(qualifier), arity);
        }
        open
    }

    fn environment(&mut self, at: usize, open: usize) {
        if self.is(at, "GetEnvironmentVariable") && self.kind(open + 1) == Tok::Str {
            let name = self.at(open + 1).trim_matches('"').to_owned();
            if !name.is_empty() {
                self.envs.push(EnvRead {
                    name,
                    scope: self.scope().and_then(|scope| u32::try_from(scope).ok()),
                    line: self.tokens[at].line,
                    access: EnvAccess::Read,
                });
            }
        }
    }

    fn doc(&self, line: u32) -> String {
        let mut lines: Vec<&str> = Vec::new();
        let mut above = line;
        while above > 1
            && let Some(text) = self.docs.get(&(above - 1))
        {
            lines.push(text);
            above -= 1;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    fn finish(mut self, capture_identities: bool) -> Parsed {
        let context_package = (!self.package.is_empty()).then(|| self.package.join("."));
        let package = self.main_namespace().or(context_package);
        let context = FileContext {
            path: self.path,
            package: package.as_deref(),
        };
        let line_of = |byte: usize| {
            let index = self.tokens.partition_point(|token| token.end < byte);
            self.tokens.get(index).map_or(1, |token| token.line)
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut identities = Vec::new();
        for def in &self.defs {
            let parent = def.parent.map(|parent| &symbols[parent]);
            let owner = parent
                .filter(|parent| def.kind == SymKind::Method && parent.kind().is_type())
                .map(|parent| parent.name)
                .unwrap_or_default();
            let inherited = parent.map_or(0, |parent| parent.flags & facts::FLAG_TEST);
            let head = &self.text[def.start..def.head.max(def.start)];
            // A constructor is written `New`.
            let written = if head.contains(def.name.as_str()) {
                def.name.as_str()
            } else {
                "New"
            };
            let definition = Definition {
                node_kind: "",
                kind: def.kind,
                name: written,
                text: head,
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|parent| (parent.kind(), parent.exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context) | inherited;
            let header = facts::normalize_space(&head.replace(" _\r\n", " ").replace(" _\n", " "));
            if capture_identities {
                identities.push(Some(header.clone()));
            }
            symbols.push(Symbol {
                kind: Some(def.kind),
                name: def.name.as_str().into(),
                parent: def.parent.and_then(|parent| u32::try_from(parent).ok()),
                owner,
                line: def.line,
                end_line: line_of(def.end),
                signature: facts::clip(&engine::compact_parameters(&header, written, 160), 160)
                    .into(),
                doc: self.doc(def.line).into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        // Names ignore case: a reference takes the spelling of the declaration in its file.
        let mut spellings: FastMap<String, &str> = FastMap::default();
        for def in &self.defs {
            spellings
                .entry(def.name.to_ascii_lowercase())
                .or_insert(&def.name);
        }
        let mut seen: FastSet<(String, Option<crate::domain::name::Name>, Option<usize>)> =
            FastSet::default();
        let mut refs: Vec<Ref> = Vec::with_capacity(self.refs.len());
        for raw in &self.refs {
            let token = self.tokens[raw.token];
            let name = spellings
                .get(&raw.name.to_ascii_lowercase())
                .map_or(raw.name.as_str(), |name| name);
            if raw.qualifier.is_none() && (self.hooks.builtin)(name)
                || raw.kind == RefKind::Value
                    && !seen.insert((name.to_owned(), raw.qualifier, raw.scope))
            {
                continue;
            }
            refs.push(Ref {
                kind: raw.kind,
                name: name.into(),
                qualifier: raw.qualifier.as_deref().map(Into::into),
                scope: raw.scope.and_then(|scope| u32::try_from(scope).ok()),
                line: token.line,
                byte: u32::try_from(token.start).unwrap_or(NO_BYTE),
                arity: raw.arity,
            });
        }
        refs.sort_by(|a, b| {
            (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
                b.line,
                &b.name,
                b.kind,
                &b.qualifier,
                b.scope,
                b.byte,
            ))
        });
        refs.dedup_by(|a, b| a.byte == b.byte && a.kind == b.kind);
        self.bindings.sort_by(|a, b| {
            (a.line, &a.name, &a.type_name, a.scope, a.value_byte).cmp(&(
                b.line,
                &b.name,
                &b.type_name,
                b.scope,
                b.value_byte,
            ))
        });
        self.bindings.dedup();
        let mut fields: Vec<Fields> = Vec::new();
        for (owner, name, written) in std::mem::take(&mut self.fields) {
            let owner = u32::try_from(owner).unwrap_or(u32::MAX);
            let type_name = engine::type_name(&written);
            match fields.iter_mut().find(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(FieldName::Text(name));
                    group.types.push(type_name);
                }
                None => fields.push(Fields {
                    owner,
                    names: vec![FieldName::Text(name)],
                    types: vec![type_name],
                }),
            }
        }
        let broken = self.broken || !self.blocks.is_empty();
        let spans = self.defs.iter().map(|def| (def.start, def.end)).collect();
        Parsed {
            facts: Facts {
                package,
                symbols,
                imports: std::mem::take(&mut self.imports),
                refs,
                bindings: std::mem::take(&mut self.bindings),
                fields,
                envs: std::mem::take(&mut self.envs),
                coverage: if broken {
                    Coverage::ParseErrors
                } else {
                    Coverage::Complete
                },
                ..Facts::default()
            },
            spans,
            identities,
            incomplete: broken,
        }
    }

    /// The first `Namespace` of the file with those around it.
    fn main_namespace(&self) -> Option<String> {
        let mut names: Vec<String> = Vec::new();
        for at in 0..self.tokens.len() {
            if self.is(at, "namespace")
                && (at == 0 || self.kind(at - 1) == Tok::Break)
                && self.kind(at + 1) == Tok::Word
            {
                let end = (at..self.tokens.len()).find(|&end| self.kind(end) == Tok::Break)?;
                names.push(self.spelled(at + 1, end));
            } else if self.is(at, "end") && self.is(at + 1, "namespace")
                || self.one_of(at, &["class", "module", "structure", "interface", "enum"])
            {
                break;
            }
        }
        let name = names.join(".");
        // `Global.Shop` stands outside of the root namespace.
        let name = name.strip_prefix("Global.").unwrap_or(&name);
        (!name.is_empty()).then(|| name.to_owned())
    }
}

/// `a.b(1).c` as `a.b().c`.
fn without_arguments(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0_usize;
    for ch in text.chars() {
        match ch {
            '(' | '<' => {
                if depth == 0 && ch == '(' {
                    out.push('(');
                }
                depth += 1;
            }
            ')' | '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && ch == ')' {
                    out.push(')');
                }
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> Parsed {
        let hooks = &crate::extract::lang::vbnet::HOOKS;
        extract("a.vb", code.as_bytes(), false, true, hooks)
    }

    fn calls(body: &str) -> Vec<String> {
        let code = format!("Class A\n Sub Run()\n{body}\n End Sub\nEnd Class\n");
        let mut refs = read(&code).facts.refs;
        refs.retain(|reference| reference.kind == RefKind::Call);
        refs.sort_by_key(|reference| reference.byte);
        refs.iter()
            .map(|reference| {
                let receiver = reference.qualifier.as_deref().unwrap_or("-");
                let receiver = receiver.strip_prefix("silphscope:").unwrap_or(receiver);
                format!("{receiver} {} {}", reference.name, reference.arity)
            })
            .collect()
    }

    #[test]
    fn statements_tell_their_calls() {
        for (body, expected) in [
            ("Await Load(1, 2)", &["- Load 2"][..]),
            ("Refresh", &["- Refresh 0"]),
            ("Await store.Load", &["store Load 0"]),
            (
                "Me.Load() : MyBase.Load()",
                &["this Load 0", "MyBase Load 0"],
            ),
            (
                "Dim a As New B.Row(1) With {.X = Load()}",
                &["B Row 1", "- Load 0"],
            ),
            (
                "app.GetService(Of Row).Load(1)",
                &["app GetService 0", "app.GetService<Row>() Load 1"],
            ),
            ("CType(a, Row).Load()", &["((Row)a) Load 0"]),
            ("Dim s = $\"{Load(1)} {b.Name:N2}\"", &["- Load 1"]),
            ("With store.Row\n .Load()\nEnd With", &["store.Row Load 0"]),
            ("x = Load( _\n 1,\n 2)", &["- Load 2"]),
            ("' Load()\nREM Load()\ns = \"Load()\"", &[]),
            ("#If A Then\nOne()\n#Else\nTwo()\n#End If", &["- One 0"]),
            (
                "Run(Sub()\n Load()\n End Sub, 2)\nLast()",
                &["- Run 2", "- Load 0", "- Last 0"],
            ),
            ("Dim rows(3) As Row\nrows(1).Load()", &["rows(1) Load 0"]),
            ("If TypeOf a Is Row Then Load()", &["- Load 0"]),
            ("Call Load(name:=1)", &["- Load 1"]),
            ("a?.b?.Load()", &["a.b Load 0"]),
            (
                "Dim x = <a b=\"1\"><%= Load(1) %>It's\nClass B\nLost()\n</a>\nLast()",
                &["- Load 1", "- Last 0"],
            ),
            ("Dim x = <a/>\nLast()", &["- Last 0"]),
            ("If a < b AndAlso c > d Then Load()", &["- Load 0"]),
            ("Dim n = x.<Row>.Value & y.@Id\nLast()", &["- Last 0"]),
            (
                "Dim q = From r In rows\n Where r.Fits(1)\n Order By Key(r)\n Select r.Go()\nLast()",
                &["r Fits 1", "- Key 1", "r Go 0", "- Last 0"],
            ),
            (
                "Dim a = 1 >\n Load()\nDim b = 2 ^\n Load(1)",
                &["- Load 0", "- Load 1"],
            ),
            (
                "If a Then Refresh Else store.Load",
                &["- Refresh 0", "store Load 0"],
            ),
            ("On Error GoTo Failed\nFailed:\nLoad()", &["- Load 0"]),
            ("[Next]()\n[Select](1)", &["- Next 0", "- Select 1"]),
            ("Dim c = \"a\"c, s = \"b\" &Bar(1)", &["- Bar 1"]),
            (
                "Dim s = $\"{Load(1):N2} {If(a, b(2)),5:Go()}\"",
                &["- Load 1", "- b 1"],
            ),
            (
                "With row\n Dim c = New Cell With {.Id = 1, .Name = .Load()}\n .Go()\nEnd With",
                &["new Cell 0", "row Go 0"],
            ),
            (
                "s = \u{201c}Load()\u{201d} \u{2019} Load()\nLast()",
                &["- Last 0"],
            ),
            ("Dim t% = Load(1)", &["- Load 1"]),
        ] {
            assert_eq!(calls(body), expected, "{body}");
        }
    }

    #[test]
    fn declarations_keep_their_place() {
        let code = "Namespace Shop.Data\n <Table>\n Public Class Row : Inherits Base\n  Private Const A = 1, B As Integer = 2\n  Public Property Name As String\n  Public ReadOnly Property Full As String\n   Get\n    Return Name\n   End Get\n  End Property\n  Sub New(id As Integer)\n  End Sub\n  Private WithEvents timer As Timer, list() As Cell\n  MustOverride Sub Go()\n  Enum Kind\n   One\n   Two = 2\n  End Enum\n  Interface IRow\n   Function Load(id As Integer) As Task(Of Row)\n  End Interface\n  Declare Function Beep Lib \"k\" (a As Integer) As Integer\n End Class\nEnd Namespace\n";
        let facts = read(code).facts;
        let symbols: Vec<String> = facts
            .symbols
            .iter()
            .map(|symbol| {
                let parent = symbol
                    .parent
                    .map_or("-", |parent| facts.symbols[parent as usize].name.as_str());
                format!(
                    "{} {parent}.{} {}-{}",
                    symbol.kind().id(),
                    symbol.name,
                    symbol.line,
                    symbol.end_line
                )
            })
            .collect();
        assert_eq!(facts.package.as_deref(), Some("Shop.Data"));
        assert_eq!(
            symbols,
            [
                "class -.Row 2-23",
                "const Row.A 4-4",
                "const Row.B 4-4",
                "method Row.Row 11-12",
                "method Row.Go 14-14",
                "enum Row.Kind 15-18",
                "const Kind.One 16-16",
                "const Kind.Two 17-17",
                "iface Row.IRow 19-21",
                "method IRow.Load 20-20",
                "method Row.Beep 22-22",
            ]
        );
        let fields: Vec<(&str, &str)> = facts.fields[0]
            .names
            .iter()
            .zip(&facts.fields[0].types)
            .filter_map(|(name, written)| Some((name.text()?, written.as_str())))
            .collect();
        assert_eq!(
            fields,
            [
                ("Name", "string"),
                ("Full", "string"),
                ("timer", "Timer"),
                ("list", "Cell")
            ]
        );
    }

    #[test]
    fn keywords_are_sorted() {
        assert!(KEYWORDS.is_sorted());
    }

    #[test]
    fn values_leave_words_of_a_query_and_texts_out() {
        let code = "Class A\n Sub Run() Handles Timer.Tick\n  Dim q = From r In Rows Where r.Id = Limit Select r\n  Dim s = $\"{Total:N2}\" & \"a\"c\n  Dim v = Reader!Name\n End Sub\nEnd Class\n";
        let refs = read(code).facts.refs;
        let mut values: Vec<&str> = refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Value && reference.qualifier.is_none())
            .map(|reference| reference.name.as_str())
            .collect();
        values.sort_unstable();
        assert_eq!(values, ["Limit", "Reader", "Rows", "Timer", "Total"]);
    }

    /// `Dim` in the lambda of a field declares no field, and an attribute of the assembly calls
    /// nothing.
    #[test]
    fn lambdas_and_attributes_keep_to_themselves() {
        let code = "<Assembly: Guid(\"a\")>\nClass A\n Private f As Action = Sub()\n   Dim inner As Row = Load()\n  End Sub\n Private size As Integer\n Function G(<Out> a As Row) As Row Implements IRow.G\n End Function\nEnd Class\n";
        let facts = read(code).facts;
        assert_eq!(facts.coverage, Coverage::Complete);
        let names: Vec<&str> = facts.fields[0]
            .names
            .iter()
            .filter_map(FieldName::text)
            .collect();
        assert_eq!(names, ["f", "size"]);
        let calls: Vec<&str> = facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| reference.name.as_str())
            .collect();
        assert_eq!(calls, ["Load"]);
        assert!(facts.symbols.iter().any(|symbol| symbol.name == "G"));
    }

    /// Every cut of a file ends, also in the middle of strings, brackets and blocks.
    #[test]
    fn cut_files_end() {
        let code = "Module A\n<X(\"a\")> _\nFunction F(Of T)(a As T, Optional b() As Row = Nothing) As (Integer, Row)\nDim s = $\"{a.B(\"x\"):N2}{ _\n c}\", r = New Row From {1}\nRun(Function(x) x.Go(), Sub()\nWith r\n.X = #1/2/2020# & &H1F & <a b=\"<%= c %>\">{<%= d %>}</a>\nEnd With\nEnd Sub)\nFor Each i In r.Items : i.Go : Next\nEnd Function\n#If A Then\n[Next]?.Go()\n#End If\nEnd Module\n";
        for end in 0..=code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
        for at in 0..code.len() {
            read(&format!("{}{}", &code[..at], &code[at + 1..]));
            read(&format!("{}({}", &code[..at], &code[at..]));
        }
    }
}
