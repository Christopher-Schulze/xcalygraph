//! Tokens of SQL in any dialect: names, quoted names, texts, dollar-quoted bodies and signs, with
//! the line of each. Comments, `COPY` data and commands of the database shells are left out.

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Kind {
    Word,
    /// `"Users"`, `` `users` ``, `[Users]`: the text is the name inside.
    Quoted,
    /// `'text'`: the text inside.
    Text,
    /// `$tag$ body $tag$`: the body.
    Body,
    Number,
    /// One sign, or [`BATCH_END`].
    Sign,
}

/// Ends a statement whatever is open: the delimiter that a script sets, `GO`, `/` of Oracle.
pub(super) const BATCH_END: &str = ";;";

/// How a backslash in front of a quote is read.
#[derive(Clone, Copy, PartialEq)]
enum Backslash {
    /// MySQL: it hides the quote.
    Hides,
    /// PostgreSQL: it is a letter, except in `E'..'`.
    Letter,
    /// Another dialect: the number of quotes on the rest of the line tells.
    Unknown,
}

/// Bytes of a line that are looked at to tell.
const LINE_BYTES: usize = 2000;

#[derive(Clone, Copy, Debug)]
pub(super) struct Token<'t> {
    pub kind: Kind,
    pub text: &'t str,
    /// Bytes of the whole token, quotes included.
    pub start: usize,
    pub end: usize,
    pub line: u32,
}

impl Token<'_> {
    pub fn is(&self, word: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(word)
    }

    pub fn sign(&self, sign: &str) -> bool {
        self.kind == Kind::Sign && self.text == sign
    }

    pub fn is_name(&self) -> bool {
        matches!(self.kind, Kind::Word | Kind::Quoted)
    }
}

pub(super) struct Tokens<'t> {
    text: &'t str,
    at: usize,
    line: u32,
    /// The delimiter that `DELIMITER //` sets.
    delimiter: Option<&'t str>,
    /// The kind and end of the token before.
    last: Option<(Kind, usize)>,
    /// `FROM stdin` stands before: rows follow the end of the statement.
    copies: u8,
    /// Whether `\n` in a string literal of a program is a line break.
    escaped: bool,
    backslash: Backslash,
    /// Whether comments nest here.
    nests: bool,
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_part(byte: u8) -> bool {
    is_start(byte) || byte.is_ascii_digit() || byte == b'$'
}

impl<'t> Tokens<'t> {
    /// `line` is the line of the first byte.
    pub fn new(text: &'t str, line: u32, escaped: bool) -> Self {
        Self {
            text,
            // A byte order mark is no name.
            at: if text.starts_with('\u{feff}') { 3 } else { 0 },
            line,
            delimiter: None,
            last: None,
            copies: 0,
            escaped,
            backslash: if text.contains('`') || text.contains("AUTO_INCREMENT") {
                Backslash::Hides
            } else if ["::", "$$", " E'"].iter().any(|sign| text.contains(sign)) {
                Backslash::Letter
            } else {
                Backslash::Unknown
            },
            nests: true,
        }
    }

    /// Moves on and counts the lines passed.
    fn pass(&mut self, end: usize) {
        let end = end.min(self.text.len());
        self.line += memchr::memchr_iter(b'\n', &self.text.as_bytes()[self.at..end]).count() as u32;
        self.at = end;
    }

    fn skip_line(&mut self) {
        let rest = &self.text.as_bytes()[self.at..];
        let end = memchr::memchr(b'\n', rest).map_or(self.text.len(), |end| self.at + end);
        self.pass(end);
    }

    /// Whether only blanks stand between the start of the line and here.
    fn starts_line(&self) -> bool {
        self.text.as_bytes()[..self.at]
            .iter()
            .rev()
            .take_while(|byte| **byte != b'\n')
            .all(u8::is_ascii_whitespace)
    }

    fn token(&mut self, kind: Kind, inside: std::ops::Range<usize>, end: usize) -> Token<'t> {
        let token = Token {
            kind,
            text: self.text.get(inside).unwrap_or_default(),
            start: self.at,
            end,
            line: self.line,
        };
        self.pass(end);
        self.last = Some((kind, end));
        self.copies = match (self.copies, kind) {
            (_, Kind::Word) if token.is("from") => 1,
            (1, Kind::Word) if token.is("stdin") => 2,
            (2, _) if !token.sign(";") => 2,
            _ => 0,
        };
        token
    }

    /// The end of `/* */`. Comments nest in PostgreSQL; `/* old/*.sql */` shows that they do not
    /// nest here.
    fn comment_end(&mut self) -> usize {
        let bytes = self.text.as_bytes();
        let (mut at, mut depth, mut first) = (self.at + 2, 1, None);
        while let Some(found) = memchr::memchr2(b'*', b'/', bytes.get(at..).unwrap_or_default()) {
            at += found;
            if bytes[at..].starts_with(b"*/") {
                depth -= 1;
                at += 2;
                first = first.or(Some(at));
                if depth == 0 || !self.nests {
                    return at;
                }
            } else if bytes[at..].starts_with(b"/*") {
                depth += 1;
                at += 2;
            } else {
                at += 1;
            }
        }
        self.nests = false;
        first.unwrap_or(bytes.len())
    }

    /// The end of a text in quotes.
    fn quoted_end(&self, quote: u8, escapes: bool) -> usize {
        let bytes = self.text.as_bytes();
        let mut at = self.at + 1;
        while let Some(found) = memchr::memchr2(quote, b'\\', bytes.get(at..).unwrap_or_default()) {
            at += found;
            if bytes[at] == b'\\' {
                let hides = escapes
                    || match self.backslash {
                        Backslash::Hides => true,
                        Backslash::Letter => false,
                        Backslash::Unknown => {
                            // `'C:\', 'x'` ends here, `'it\'s', 'x'` leaves a quote over.
                            let rest = bytes.get(at + 2..).unwrap_or_default();
                            let rest = &rest[..rest.len().min(LINE_BYTES)];
                            let line = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
                            memchr::memchr_iter(quote, &rest[..line]).count() % 2 == 1
                        }
                    };
                at += if hides && quote != b'`' { 2 } else { 1 };
            } else if bytes.get(at + 1) == Some(&quote) {
                at += 2;
            } else {
                return at;
            }
        }
        bytes.len()
    }

    /// Whether nothing but blanks follows on the line.
    fn ends_line(&self, end: usize) -> bool {
        self.text.as_bytes()[end..]
            .iter()
            .take_while(|byte| **byte != b'\n')
            .all(u8::is_ascii_whitespace)
    }

    fn batch_end(&mut self, end: usize) -> Token<'t> {
        let mut token = self.token(Kind::Sign, self.at..end, end);
        token.text = BATCH_END;
        token
    }
}

impl<'t> Iterator for Tokens<'t> {
    type Item = Token<'t>;

    fn next(&mut self) -> Option<Token<'t>> {
        let text = self.text;
        let bytes = text.as_bytes();
        loop {
            let byte = *bytes.get(self.at)?;
            let rest = &bytes[self.at..];
            if byte.is_ascii_whitespace() {
                self.pass(self.at + 1);
                continue;
            }
            if let Some(delimiter) = self.delimiter
                && text[self.at..].starts_with(delimiter)
            {
                return Some(self.batch_end(self.at + delimiter.len()));
            }
            let comment = rest.starts_with(b"--")
                || byte == b'#' && (self.backslash == Backslash::Hides || self.starts_line())
                || rest.starts_with(b"//") && self.starts_line();
            if comment {
                self.skip_line();
                continue;
            }
            // `/*!50001 CREATE VIEW .. */` is code for MySQL.
            if rest.starts_with(b"/*!") || rest.starts_with(b"*/") {
                let digits = rest[2..]
                    .iter()
                    .position(|byte| *byte != b'!' && !byte.is_ascii_digit());
                self.pass(self.at + 2 + digits.unwrap_or(0));
                continue;
            }
            if rest.starts_with(b"/*") {
                let end = self.comment_end();
                self.pass(end);
                continue;
            }
            // Comments and statements of Jinja
            if let Some(close) = [(b"{#", b"#}"), (b"{%", b"%}")]
                .iter()
                .find(|(open, _)| rest.starts_with(*open))
                .and_then(|(_, close)| {
                    memchr::memmem::find(&rest[..rest.len().min(LINE_BYTES)], *close)
                })
            {
                self.pass(self.at + close + 2);
                continue;
            }
            if byte == b'/' && !self.escaped && self.starts_line() && self.ends_line(self.at + 1) {
                return Some(self.batch_end(self.at + 1));
            }
            if byte == b'\\' {
                if self.escaped && matches!(bytes.get(self.at + 1), Some(b'n' | b't' | b'r')) {
                    self.pass(self.at + 2);
                    continue;
                }
                // `\"Users\"` in a string literal of a program
                if self.escaped
                    && rest.starts_with(b"\\\"")
                    && let Some(length) =
                        memchr::memmem::find(&rest[2..rest.len().min(LINE_BYTES)], b"\\\"")
                {
                    let inside = self.at + 2..self.at + 2 + length;
                    let end = inside.end + 2;
                    return Some(self.token(Kind::Quoted, inside, end));
                }
                // `\connect shop` of psql
                if !self.escaped && self.starts_line() {
                    self.skip_line();
                    continue;
                }
            }
            if byte == b';' && self.copies == 2 {
                let end = self.at + 1;
                let token = self.token(Kind::Sign, self.at..end, end);
                let data = memchr::memmem::find(&bytes[self.at..], b"\n\\.");
                self.pass(data.map_or(self.at, |data| self.at + data + 3));
                return Some(token);
            }
            if byte == b'$' {
                let tag = rest[1..]
                    .iter()
                    .position(|byte| !is_part(*byte) || *byte == b'$')
                    .unwrap_or(rest.len() - 1);
                let opens = rest.get(tag + 1) == Some(&b'$')
                    && !rest.get(1).is_some_and(u8::is_ascii_digit);
                if opens {
                    let inside = self.at + tag + 2;
                    let mark = &bytes[self.at..inside];
                    let close = memchr::memmem::find(&bytes[inside..], mark)
                        .map_or(text.len(), |close| inside + close);
                    let end = (close + mark.len()).min(text.len());
                    return Some(self.token(Kind::Body, inside..close, end));
                }
            }
            if matches!(byte, b'\'' | b'"' | b'`') {
                let escapes = self.last == Some((Kind::Word, self.at))
                    && text[..self.at].ends_with(['e', 'E']);
                let close = self.quoted_end(byte, escapes);
                let kind = if byte == b'\'' {
                    Kind::Text
                } else {
                    Kind::Quoted
                };
                let end = (close + 1).min(text.len());
                return Some(self.token(kind, self.at + 1..close, end));
            }
            // `[Order Details]`, but not `ids[1]` and `ARRAY[a, b]`.
            if byte == b'['
                && !self.last.is_some_and(|(kind, end)| {
                    end == self.at
                        && matches!(kind, Kind::Word | Kind::Quoted | Kind::Sign)
                        && !text[..end].ends_with(['.', '(', ','])
                })
                && rest.get(1).is_some_and(|byte| is_start(*byte))
                && let Some(close) = rest[1..].iter().position(|byte| {
                    !is_part(*byte) && !matches!(byte, b' ' | b'-' | b'\'' | b'&' | b'/')
                })
                && rest[close + 1] == b']'
            {
                let end = self.at + close + 2;
                return Some(self.token(Kind::Quoted, self.at + 1..end - 1, end));
            }
            if is_start(byte) {
                let length = rest
                    .iter()
                    .position(|byte| !is_part(*byte))
                    .unwrap_or(rest.len());
                // `END$$` ends at the delimiter.
                let length = self
                    .delimiter
                    .and_then(|delimiter| text[self.at..self.at + length].find(delimiter))
                    .filter(|cut| *cut > 0)
                    .unwrap_or(length);
                let end = self.at + length;
                let word = &text[self.at..end];
                if !self.escaped && self.starts_line() {
                    if word.eq_ignore_ascii_case("delimiter") {
                        self.pass(end);
                        let start = self.at;
                        self.skip_line();
                        let delimiter = text[start..self.at].trim();
                        self.delimiter = (!matches!(delimiter, "" | ";")).then_some(delimiter);
                        continue;
                    }
                    // `GO` of SQL Server ends a batch.
                    if word.eq_ignore_ascii_case("go") && self.ends_line(end) {
                        return Some(self.batch_end(end));
                    }
                }
                return Some(self.token(Kind::Word, self.at..end, end));
            }
            if byte.is_ascii_digit() {
                let length = rest
                    .iter()
                    .position(|byte| !is_part(*byte) && *byte != b'.')
                    .unwrap_or(rest.len());
                let end = self.at + length;
                return Some(self.token(Kind::Number, self.at..end, end));
            }
            let end = self.at + 1;
            return Some(self.token(Kind::Sign, self.at..end, end));
        }
    }
}
