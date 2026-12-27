//! Tokens of C#. Texts have four forms (`"a\n"`, `@"a"`, `"""a"""` and each with `$`), and the
//! expressions inside a `$` text are tokens of their own.
//!
//! A text with `{..}` in it is cut there: a `RawStr` token is a part in front of an expression, a
//! `Str` token ends the text. The part behind an expression starts with its `}`, or with the `:`
//! of a format. A line that starts with `#` is one `Regex` token, without its comment.

use super::lexer::{Tok, Token};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Regular,
    Verbatim,
    Raw,
}

/// A text that is open.
#[derive(Clone, Copy)]
struct Text {
    form: Form,
    /// Signs `$` in front, which is also the number of braces around an expression.
    dollars: usize,
    /// Quotes at each end of a raw text.
    quotes: usize,
}

/// The expression of a text, with the brackets that are open in it.
struct Hole {
    text: Text,
    depth: u32,
}

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    /// Only blanks stand in front on this line.
    fresh: bool,
    holes: Vec<Hole>,
    tokens: Vec<Token>,
}

/// The tokens of `src`, comments and directives included, in source order. What the language does
/// not allow is a `bad` token, and the last one.
pub fn tokens(src: &[u8]) -> Vec<Token> {
    let mut reader = Reader {
        src,
        pos: if src.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        },
        line: 1,
        fresh: true,
        holes: Vec::new(),
        tokens: Vec::with_capacity(src.len() / 5),
    };
    while reader.pos < src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    if !reader.holes.is_empty() {
        reader.spoil();
    }
    reader.tokens
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// `1_000`
fn digits(text: &[u8], digit: fn(&u8) -> bool) -> bool {
    text.first()
        .is_some_and(|byte| digit(byte) || *byte == b'_')
        && text.last().is_some_and(digit)
        && text.iter().all(|byte| digit(byte) || *byte == b'_')
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    /// Emits the bytes from `start` to the current place.
    fn push(&mut self, kind: Tok, start: usize, line: u32) {
        self.fresh = false;
        self.pos = self.pos.min(self.src.len());
        self.tokens.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            bad: false,
        });
    }

    fn spoil(&mut self) {
        if let Some(last) = self.tokens.last_mut() {
            last.bad = true;
        }
    }

    fn push_bad(&mut self, kind: Tok, start: usize, line: u32) {
        self.push(kind, start, line);
        self.spoil();
    }

    fn sign(&mut self) {
        let start = self.pos;
        self.pos += 1;
        self.push(Tok::Punct, start, self.line);
    }

    /// The character here when it is not ASCII.
    fn wide(&self) -> Option<char> {
        let rest = &self.src[self.pos..];
        let length = match rest.first()? {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => return None,
        };
        std::str::from_utf8(rest.get(..length)?)
            .ok()?
            .chars()
            .next()
    }

    fn token(&mut self) {
        let start = self.pos;
        let byte = self.at(0);
        match byte {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
                self.fresh = true;
            }
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
            b'#' if self.fresh && self.holes.is_empty() => self.directive(),
            b'/' if self.at(1) == b'/' => {
                while self.pos < self.src.len() && !matches!(self.at(0), b'\n' | b'\r') {
                    self.pos += 1;
                }
                self.push(Tok::LineComment, start, self.line);
            }
            b'/' if self.at(1) == b'*' => self.block_comment(),
            b'"' => self.open_text(start, 0, false),
            b'@' | b'$' => self.prefixed(),
            b'\'' => self.character(),
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            b'.' if self.at(1) == b'.' => {
                // `1..5` is a range and no `.5`.
                self.sign();
                self.sign();
            }
            b'_' | b'\\' => self.word(),
            _ if byte.is_ascii_alphabetic() => self.word(),
            0x80.. => match self.wide() {
                Some(blank) if blank.is_whitespace() || blank == '\u{feff}' => {
                    self.pos += blank.len_utf8();
                }
                Some(letter) if letter.is_alphabetic() => self.word(),
                _ => {
                    self.pos += 1;
                    self.push_bad(Tok::Punct, start, self.line);
                }
            },
            _ => {
                if self.in_hole(byte) {
                    return;
                }
                self.sign();
            }
        }
    }

    /// Counts the brackets of an expression in a text; true where the text goes on.
    fn in_hole(&mut self, byte: u8) -> bool {
        let start = self.pos;
        let previous = self.pos.checked_sub(1).map_or(0, |at| self.src[at]);
        let next = self.at(1);
        let Some(hole) = self.holes.last_mut() else {
            return false;
        };
        match byte {
            b'(' | b'[' | b'{' => hole.depth += 1,
            b')' | b']' | b'}' if hole.depth > 0 => hole.depth -= 1,
            b'}' => {
                let text = hole.text;
                self.holes.pop();
                self.behind_hole(text, start);
                return true;
            }
            b':' if hole.depth == 0 && next != b':' && previous != b':' => {
                let text = hole.text;
                self.holes.pop();
                self.format();
                self.behind_hole(text, start);
                return true;
            }
            _ => {}
        }
        false
    }

    /// Over `:N2` up to the closing brace; `{{` and `}}` in it are braces of the format.
    fn format(&mut self) {
        let mut open = 0u32;
        while self.pos < self.src.len() {
            match self.at(0) {
                b'{' if self.at(1) == b'{' => {
                    open += 1;
                    self.pos += 2;
                }
                b'}' if self.at(1) == b'}' && open > 0 => {
                    open -= 1;
                    self.pos += 2;
                }
                b'{' | b'}' | b'"' | b'\n' => return,
                _ => self.pos += 1,
            }
        }
    }

    /// The text from the closing braces of its expression on.
    fn behind_hole(&mut self, text: Text, start: usize) {
        let braces = self.src[self.pos..]
            .iter()
            .take(text.dollars)
            .take_while(|byte| **byte == b'}')
            .count();
        self.pos += braces;
        // `{size:}` has a format without a text.
        if braces < text.dollars || self.src[self.pos - braces - 1] == b':' {
            return self.push_bad(Tok::Str, start, self.line);
        }
        self.text(text, start);
    }

    fn block_comment(&mut self) {
        let (start, line) = (self.pos, self.line);
        self.pos += 2;
        while self.pos < self.src.len() {
            if self.at(0) == b'*' && self.at(1) == b'/' {
                self.pos += 2;
                return self.push(Tok::BlockComment, start, line);
            }
            self.line += u32::from(self.at(0) == b'\n');
            self.pos += 1;
        }
        self.push_bad(Tok::BlockComment, start, line);
    }

    /// `#if A && B`, `#region Name`, `#pragma warning disable X`
    fn directive(&mut self) {
        let start = self.pos;
        let rest = &self.src[start..];
        let length = rest
            .iter()
            .position(|byte| matches!(byte, b'\n' | b'\r'))
            .unwrap_or(rest.len());
        let line = &rest[..length];
        let name = line[1..].trim_ascii_start();
        // The other directives take the rest of the line as their text.
        let commented = [&b"if"[..], b"el", b"endif", b"pragma", b"nullable"]
            .iter()
            .any(|word| name.starts_with(word));
        let comment = line
            .windows(2)
            .position(|pair| matches!(pair, b"//" | b"/*"))
            .filter(|_| commented);
        self.pos += line[..comment.unwrap_or(length)].trim_ascii_end().len();
        self.push(Tok::Regex, start, self.line);
    }

    /// `@"..."`, `$"..."`, `$@"..."`, `$$"""..."""` or `@name`.
    fn prefixed(&mut self) {
        let start = self.pos;
        let signs = self.src[start..]
            .iter()
            .take_while(|byte| matches!(byte, b'@' | b'$'))
            .count();
        let verbatim = memchr::memchr_iter(b'@', &self.src[start..start + signs]).count();
        if self.at(signs) == b'"' && verbatim <= 1 {
            self.pos += signs;
            return self.open_text(start, signs - verbatim, verbatim == 1);
        }
        if signs == 1 && verbatim == 1 {
            self.pos += 1;
            let letter = self.at(0).is_ascii_alphabetic()
                || matches!(self.at(0), b'_' | b'\\')
                || self.wide().is_some_and(char::is_alphabetic);
            if letter {
                return self.word_from(start);
            }
        }
        self.pos = start + 1;
        self.push_bad(Tok::Punct, start, self.line);
    }

    /// A text whose first quote stands here.
    fn open_text(&mut self, start: usize, dollars: usize, verbatim: bool) {
        let quotes = self.src[self.pos..]
            .iter()
            .take_while(|byte| **byte == b'"')
            .count();
        let form = match (verbatim, quotes) {
            (true, _) => Form::Verbatim,
            (false, 3..) => Form::Raw,
            _ => Form::Regular,
        };
        self.pos += if form == Form::Raw { quotes } else { 1 };
        if form != Form::Raw && dollars > 1 {
            return self.push_bad(Tok::Str, start, self.line);
        }
        let text = Text {
            form,
            dollars,
            quotes,
        };
        self.text(text, start);
    }

    /// The part of an open text from `start` up to its end or its next expression.
    fn text(&mut self, text: Text, start: usize) {
        // The part behind an expression can start on a later line than the text itself.
        let line = self.line;
        while self.pos < self.src.len() {
            match self.at(0) {
                b'\n' if text.form == Form::Regular => break,
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                b'\\' if text.form == Form::Regular => match self.escape() {
                    Some(length) => self.pos += length,
                    None => break,
                },
                b'"' if text.form == Form::Raw => {
                    let run = self.run(b'"');
                    self.pos += run;
                    if run > text.quotes {
                        break;
                    }
                    if run == text.quotes {
                        return self.close_text(text, start, line);
                    }
                }
                b'"' if text.form == Form::Verbatim && self.at(1) == b'"' => self.pos += 2,
                b'"' => {
                    self.pos += 1;
                    return self.close_text(text, start, line);
                }
                b'{' if text.dollars > 0 => {
                    let run = self.run(b'{');
                    if text.form == Form::Raw {
                        self.pos += run;
                        if run != text.dollars {
                            // Braces of the text next to an expression, which the grammar misses.
                            super::beyond_grammar();
                        }
                        if run < text.dollars {
                            continue;
                        }
                        if run >= 2 * text.dollars {
                            break;
                        }
                    } else {
                        // `{{` is a brace.
                        self.pos += run;
                        if run.is_multiple_of(2) {
                            continue;
                        }
                    }
                    self.holes.push(Hole { text, depth: 0 });
                    return self.push(Tok::RawStr, start, line);
                }
                b'}' if text.dollars > 0 && text.form != Form::Raw => {
                    if self.at(1) != b'}' {
                        break;
                    }
                    self.pos += 2;
                }
                _ => self.pos += 1,
            }
        }
        self.push_bad(Tok::Str, start, line);
    }

    fn run(&self, byte: u8) -> usize {
        self.src[self.pos..]
            .iter()
            .take_while(|found| **found == byte)
            .count()
    }

    fn close_text(&mut self, text: Text, start: usize, line: u32) {
        if text.dollars == 0 && matches!(self.at(0), b'u' | b'U') && self.at(1) == b'8' {
            self.pos += 2;
        }
        self.push(Tok::Str, start, line);
        if is_word_byte(self.at(0)) {
            self.spoil();
        }
    }

    /// Length of the escape here.
    fn escape(&self) -> Option<usize> {
        let hex = |most: usize| {
            self.src[(self.pos + 2).min(self.src.len())..]
                .iter()
                .take(most)
                .take_while(|byte| byte.is_ascii_hexdigit())
                .count()
        };
        match self.at(1) {
            b'x' => Some(hex(4))
                .filter(|count| *count > 0)
                .map(|count| count + 2),
            b'u' => (hex(4) == 4).then_some(6),
            b'U' => (hex(8) == 8).then_some(10),
            b'a' | b'b' | b'e' | b'f' | b'n' | b'r' | b't' | b'v' | b'\'' | b'"' | b'\\' | b'0' => {
                Some(2)
            }
            _ => None,
        }
    }

    fn character(&mut self) {
        let start = self.pos;
        let length = match self.at(1) {
            b'\\' => {
                self.pos += 1;
                let length = self.escape();
                self.pos -= 1;
                length.unwrap_or(0)
            }
            b'\'' | b'\n' | b'\r' => 0,
            0x80.. => {
                self.pos += 1;
                let length = self.wide().map_or(0, char::len_utf8);
                self.pos -= 1;
                length
            }
            _ => 1,
        };
        self.pos += length + 1;
        let closed = length > 0 && self.at(0) == b'\'';
        self.pos += usize::from(closed);
        self.push(Tok::Rune, start, self.line);
        if !closed {
            self.spoil();
        }
    }

    /// `1_000L`, `0xFFu`, `0b10`, `.5e-3f`, `2m`
    fn number(&mut self) {
        let start = self.pos;
        let run = |from: usize| {
            self.src[from.min(self.src.len())..]
                .iter()
                .take_while(|byte| is_word_byte(**byte))
                .count()
        };
        let radix: Option<fn(&u8) -> bool> = match (self.at(0), self.at(1)) {
            (b'0', b'x' | b'X') => Some(u8::is_ascii_hexdigit),
            (b'0', b'b' | b'B') => Some(|byte: &u8| matches!(byte, b'0' | b'1')),
            _ => None,
        };
        if let Some(digit) = radix {
            let end = start + run(start);
            let valid = digits(without_suffix(&self.src[start + 2..end]), digit);
            self.pos = end;
            self.push(Tok::Number, start, self.line);
            if !valid {
                self.spoil();
            }
            return;
        }
        let decimal = |from: usize| {
            self.src[from.min(self.src.len())..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit() || **byte == b'_')
                .count()
        };
        let whole = decimal(start);
        let mut valid = whole == 0 || digits(&self.src[start..start + whole], u8::is_ascii_digit);
        let mut end = start + whole;
        let mut real = false;
        let byte = |at: usize| self.src.get(at).copied().unwrap_or(0);
        if byte(end) == b'.' && byte(end + 1).is_ascii_digit() {
            let part = decimal(end + 1);
            valid &= digits(&self.src[end + 1..end + 1 + part], u8::is_ascii_digit);
            end += 1 + part;
            real = true;
        }
        if matches!(byte(end), b'e' | b'E') {
            let signed = usize::from(matches!(byte(end + 1), b'+' | b'-'));
            valid &= byte(end + 1 + signed).is_ascii_digit();
            end += 1 + signed + decimal(end + 1 + signed);
            real = true;
        }
        let tail = &self.src[end.min(self.src.len())..end.min(self.src.len()) + run(end)];
        valid &= match tail {
            [] | [b'f' | b'F' | b'd' | b'D' | b'm' | b'M'] => true,
            _ => !real && without_suffix(tail).is_empty(),
        };
        self.pos = end + tail.len();
        self.push(Tok::Number, start, self.line);
        if !valid {
            self.spoil();
        }
    }

    fn word(&mut self) {
        self.word_from(self.pos);
    }

    /// A word whose first letter stands here; `start` can be the `@` in front of it.
    fn word_from(&mut self, start: usize) {
        loop {
            while is_word_byte(self.at(0)) {
                self.pos += 1;
            }
            match self.at(0) {
                b'\\' if matches!(self.at(1), b'u' | b'U') => match self.escape() {
                    Some(length) => self.pos += length,
                    None => return self.push_bad(Tok::Word, start, self.line),
                },
                b'\\' => {
                    self.pos += 1;
                    return self.push_bad(Tok::Word, start, self.line);
                }
                0x80.. => match self.wide() {
                    Some(letter) if !letter.is_whitespace() && letter != '\u{feff}' => {
                        self.pos += letter.len_utf8();
                    }
                    _ => break,
                },
                _ => break,
            }
        }
        self.push(Tok::Word, start, self.line);
    }
}

/// An integer without its `u`, `L` or `ul`.
fn without_suffix(text: &[u8]) -> &[u8] {
    match text {
        [rest @ .., b'u' | b'U', b'l' | b'L'] | [rest @ .., b'l' | b'L', b'u' | b'U'] => rest,
        [rest @ .., b'u' | b'U' | b'l' | b'L'] => rest,
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each token with a letter for its kind; a bad one ends with `!`.
    fn read(source: &str) -> Vec<String> {
        tokens(source.as_bytes())
            .iter()
            .map(|token| {
                let kind = match token.kind {
                    Tok::Word => "w",
                    Tok::Number => "n",
                    Tok::Str => "s",
                    Tok::RawStr => "p",
                    Tok::Rune => "c",
                    Tok::Regex => "d",
                    Tok::LineComment | Tok::BlockComment => "/",
                    _ => "",
                };
                let text = &source[token.start as usize..token.end as usize];
                format!("{kind}{text}{}", if token.bad { "!" } else { "" })
            })
            .collect()
    }

    #[test]
    fn texts_of_every_form() {
        assert_eq!(
            read(r#""a\"b" ""u8 "\x1f""#),
            [r#"s"a\"b""#, "s\"\"u8", r#"s"\x1f""#]
        );
        assert_eq!(
            read(r#"@"C:\" + @"a""b""#),
            [r#"s@"C:\""#, "+", r#"s@"a""b""#]
        );
        assert_eq!(
            read("\"\"\"a \"\"b\"\"\n\"\"\" x"),
            ["s\"\"\"a \"\"b\"\"\n\"\"\"", "wx"]
        );
        assert_eq!(read(r"'\'' '\u0041' 'ß'"), [r"c'\''", r"c'\u0041'", "c'ß'"]);
    }

    #[test]
    fn expressions_in_texts_are_tokens() {
        assert_eq!(
            read(r#"$"a {b[0]} {{c}} {d,5:N2}""#),
            [
                "p$\"a {",
                "wb",
                "[",
                "n0",
                "]",
                "p} {{c}} {",
                "wd",
                ",",
                "n5",
                "s:N2}\""
            ]
        );
        assert_eq!(
            read(r#"$"{$"{a}"}{(b ? c : d)}""#),
            [
                "p$\"{", "p$\"{", "wa", "s}\"", "p}{", "(", "wb", "?", "wc", ":", "wd", ")", "s}\""
            ]
        );
        assert_eq!(
            read("$$\"\"\"{a} {{b}} \"c\" \"\"\""),
            ["p$$\"\"\"{a} {{", "wb", "s}} \"c\" \"\"\""]
        );
        assert_eq!(
            read(r#"$@"\{a}""" @$"{b}""#),
            [r#"p$@"\{"#, "wa", r#"s}""""#, r#"p@$"{"#, "wb", r#"s}""#]
        );
        assert_eq!(read(r#"$"{{{a}}}""#), ["p$\"{{{", "wa", "s}}}\""]);
    }

    #[test]
    fn numbers_and_ranges() {
        assert_eq!(
            read("1..5 1_000L 0xFFul 0b1_0 .5e-3f 2m 1e5 1.F"),
            [
                "n1", ".", ".", "n5", "n1_000L", "n0xFFul", "n0b1_0", "n.5e-3f", "n2m", "n1e5",
                "n1", ".", "wF"
            ]
        );
        for wrong in ["1_", "1x", "0x", "1e", "1.5L", "0b2"] {
            assert!(
                tokens(wrong.as_bytes()).iter().any(|token| token.bad),
                "{wrong}"
            );
        }
    }

    #[test]
    fn directives_are_lines() {
        assert_eq!(
            read("#if A && B // c\nx # y\n  # endif\n#region a // b\r\nz"),
            [
                "d#if A && B",
                "/// c",
                "wx",
                "#",
                "wy",
                "d# endif",
                "d#region a // b",
                "wz"
            ]
        );
    }

    #[test]
    fn words_keep_their_sign_and_lines_count() {
        assert_eq!(
            read("\u{feff}@class Größe a\\u0041"),
            ["w@class", "wGröße", "wa\\u0041"]
        );
        let lines: Vec<u32> = tokens(b"a\n/* \n */ b @\"\n\" c")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 2, 3, 3, 4]);
    }

    #[test]
    fn open_ends_are_bad() {
        for wrong in [
            "\"a", "\"a\n\"", "$\"{a", "$\"{a\"", "$\"}\"", "'a", "''", "/* a", "@", "\"\"\"a",
        ] {
            assert!(
                tokens(wrong.as_bytes())
                    .last()
                    .is_some_and(|token| token.bad),
                "{wrong}"
            );
        }
    }
}
