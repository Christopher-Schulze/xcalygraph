//! Tokens of OCaml 4 and 5. A sign is as long as the language reads it: `[@@`, `>>=`, `.%`, `let*`.
//! An attribute is a stream of its own, because `[@inline]` may stand between any two tokens.

use super::lexer::{Tok, Token};

struct Reader<'a> {
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    line: u32,
    tokens: Vec<Token>,
}

/// The tokens of `text` with its comments. `#!` lines and `# 1 "file"` are `Regex` tokens, which
/// mean nothing. An unfinished text or comment and a stray byte are `bad` tokens, behind which
/// nothing follows.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut reader = Reader {
        src: text.as_bytes(),
        text,
        pos: 0,
        line: 1,
        tokens: Vec::with_capacity(text.len() / 4),
    };
    if text.starts_with("#!") {
        reader.rest_of_line();
        reader.push(Tok::Regex, 0, 1, false);
    }
    while reader.pos < reader.src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    reader.tokens
}

/// The tokens that the parser reads, by their place in the list of all, without those of the
/// attributes `[@..]`, which stand beside with the place in front of which they were written.
#[derive(Default)]
pub struct Stream {
    pub sig: Vec<usize>,
    pub attributes: Vec<Attribute>,
}

pub struct Attribute {
    pub before: usize,
    /// The tokens `[@` and `]`.
    pub open: usize,
    pub close: usize,
    pub inside: Stream,
}

const MAX_DEPTH: usize = 50;

/// Nothing if the brackets do not match.
pub fn stream(text: &str, tokens: &[Token]) -> Option<Stream> {
    let mut parts = Parts {
        text,
        tokens,
        next: 0,
    };
    parts.read(0)
}

struct Parts<'a> {
    text: &'a str,
    tokens: &'a [Token],
    next: usize,
}

impl Parts<'_> {
    /// Reads up to the end, or at a depth up to the bracket that closes the attribute.
    fn read(&mut self, depth: usize) -> Option<Stream> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut stream = Stream::default();
        let mut open = 0usize;
        while let Some(token) = self.tokens.get(self.next) {
            let at = self.next;
            self.next += 1;
            if matches!(
                token.kind,
                Tok::LineComment | Tok::BlockComment | Tok::Regex
            ) {
                continue;
            }
            let sign = &self.text[token.start as usize..token.end as usize];
            if token.kind != Tok::Punct {
                stream.sig.push(at);
                continue;
            }
            if sign == "[@" {
                let inside = self.read(depth + 1)?;
                stream.attributes.push(Attribute {
                    before: stream.sig.len(),
                    open: at,
                    close: self.next - 1,
                    inside,
                });
                continue;
            }
            if sign.starts_with('[') {
                open += 1;
            } else if sign.ends_with(']') {
                if open == 0 {
                    return (depth > 0 && sign == "]").then_some(stream);
                }
                open -= 1;
            }
            stream.sig.push(at);
        }
        (depth == 0).then_some(stream)
    }
}

/// Bytes of an infix or prefix operator.
fn is_symbol(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'$'
            | b'%'
            | b'&'
            | b'*'
            | b'+'
            | b'-'
            | b'.'
            | b'/'
            | b':'
            | b'<'
            | b'='
            | b'>'
            | b'?'
            | b'@'
            | b'^'
            | b'|'
            | b'~'
    )
}

fn is_letter(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

fn is_part(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '\'') || ('\u{300}'..'\u{370}').contains(&ch)
}

/// Whether a name may start with this byte: a letter, `_` or a byte of a longer character.
fn starts_name(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    fn ahead(&self, sign: &str) -> bool {
        self.src[self.pos..].starts_with(sign.as_bytes())
    }

    /// Emits the bytes from `start` to the current place.
    fn push(&mut self, kind: Tok, start: usize, line: u32, bad: bool) {
        self.pos = self.pos.min(self.src.len());
        self.tokens.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            bad,
        });
    }

    fn rest_of_line(&mut self) {
        let rest = &self.src[self.pos..];
        self.pos += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
    }

    /// Steps over one byte and counts the lines.
    fn skip(&mut self) {
        self.line += u32::from(self.at(0) == b'\n');
        self.pos += 1;
    }

    fn token(&mut self) {
        let (start, line) = (self.pos, self.line);
        match self.at(0) {
            b' ' | b'\t' | b'\r' | b'\n' | 0x0c => self.skip(),
            b'(' if self.at(1) == b'*' => {
                self.pos += 2;
                let closed = self.comment();
                self.push(Tok::BlockComment, start, line, !closed);
            }
            b'"' => {
                self.pos += 1;
                let closed = self.string(true);
                self.push(Tok::Str, start, line, !closed);
            }
            b'{' => {
                if let Some(closed) = self.quoted() {
                    return self.push(Tok::RawStr, start, line, !closed);
                }
                self.pos += if self.at(1) == b'<' { 2 } else { 1 };
                self.push(Tok::Punct, start, line, false);
            }
            b'\'' => {
                if let Some(length) = self.character() {
                    self.line += u32::from(matches!(self.at(1), b'\n' | b'\r'));
                    self.pos += length;
                    return self.push(Tok::Rune, start, line, false);
                }
                self.pos += 1;
                self.push(Tok::Punct, start, line, false);
            }
            b'0'..=b'9' => self.number(),
            b'#' if self.is_line_number() => {
                self.rest_of_line();
                self.push(Tok::Regex, start, line, false);
            }
            b'\\' if self.at(1) == b'#' && starts_name(self.at(2)) => {
                self.pos += 2;
                self.name(start);
            }
            byte if starts_name(byte) => self.name(start),
            byte => {
                let length = self.sign(byte);
                self.pos += length.max(1);
                self.push(Tok::Punct, start, line, length == 0);
            }
        }
    }

    /// A name or a word of the language; `let*` and `and+` are one sign.
    fn name(&mut self, start: usize) {
        let from = self.pos;
        let mut bad = false;
        for ch in self.text[from..].chars() {
            if !is_part(ch) || self.pos == from && !is_letter(ch) {
                break;
            }
            self.pos += ch.len_utf8();
        }
        if self.pos == from {
            self.pos += 1;
            bad = true;
            while !self.text.is_char_boundary(self.pos) {
                self.pos += 1;
            }
        }
        let word = &self.src[start..self.pos];
        let binds = matches!(
            self.at(0),
            b'$' | b'&' | b'*' | b'+' | b'-' | b'/' | b'<' | b'=' | b'>' | b'@' | b'^' | b'|'
        );
        if binds && (word == b"let" || word == b"and") {
            while is_symbol(self.at(0)) {
                self.pos += 1;
            }
            return self.push(Tok::Punct, start, self.line, false);
        }
        self.push(Tok::Word, start, self.line, bad);
    }

    /// Bytes of the sign at the current place; none if the language has no such sign.
    fn sign(&self, byte: u8) -> usize {
        match byte {
            b'(' | b')' | b'}' | b']' | b',' | b'`' => 1,
            b';' => 1 + usize::from(self.at(1) == b';'),
            b'[' => {
                let longer = ["[@@@", "[@@", "[%%", "[@", "[%", "[|", "[<", "[>", "[:"];
                let found = longer.iter().find(|sign| self.ahead(sign));
                found.map_or(1, |sign| sign.len())
            }
            b':' if matches!(self.at(1), b':' | b'=' | b'>' | b']') => 2,
            b':' => 1,
            b'>' if matches!(self.at(1), b']' | b'}') => 2,
            b'|' if self.at(1) == b']' => 2,
            b'.' if self.at(1) == b'.' => 2,
            b'.' if matches!(self.at(1), b'~' | b'<') || !is_symbol(self.at(1)) => 1,
            b'!' | b'?' | b'~' | b'.' => self.symbols(),
            b'#' => {
                let hash = |byte: u8| is_symbol(byte) || byte == b'#';
                1 + self.src[self.pos + 1..]
                    .iter()
                    .take_while(|byte| hash(**byte))
                    .count()
            }
            byte if is_symbol(byte) => self.symbols(),
            _ => 0,
        }
    }

    fn symbols(&self) -> usize {
        self.src[self.pos..]
            .iter()
            .take_while(|byte| is_symbol(**byte))
            .count()
    }

    /// `# 12 "file.mly"` at the start of a line.
    fn is_line_number(&self) -> bool {
        if self.pos > 0 && self.src[self.pos - 1] != b'\n' {
            return false;
        }
        let rest = self.src[self.pos + 1..].trim_ascii_start();
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let behind = rest[digits..].trim_ascii_start();
        let skipped = self.src.len() - self.pos - behind.len();
        digits > 0
            && behind.starts_with(b"\"")
            && !self.src[self.pos..self.pos + skipped].contains(&b'\n')
    }

    /// Bytes of the character at the current place: `'a'`, `'\n'`, `'\x41'`, `'\\'`. A quote in
    /// front of anything else starts the name of a type.
    fn character(&self) -> Option<usize> {
        let length = match self.at(1) {
            b'\\' => match self.at(2) {
                b'\\' | b'\'' | b'"' | b'n' | b't' | b'b' | b'r' | b' ' => 3,
                b'0'..=b'9' if self.digits(3, 2, 10) => 5,
                b'x' if self.digits(3, 2, 16) => 5,
                b'o' if self.digits(3, 3, 8) => 6,
                _ => return None,
            },
            b'\'' | 0 => return None,
            b'\r' => {
                let breaks = self.src[self.pos + 1..].iter();
                let length = 1 + breaks.take_while(|byte| **byte == b'\r').count();
                (self.at(length) == b'\n').then_some(length + 1)?
            }
            byte if byte < 0x80 => 2,
            _ => 1 + self.text[self.pos + 1..].chars().next()?.len_utf8(),
        };
        (self.at(length) == b'\'').then_some(length + 1)
    }

    fn digits(&self, from: usize, count: usize, radix: u32) -> bool {
        (from..from + count).all(|offset| char::from(self.at(offset)).is_digit(radix))
    }

    /// Behind the opening quote; `code` is false in a comment. Any byte may follow a backslash, the
    /// grammar knows the escapes that mean something only.
    fn string(&mut self, code: bool) -> bool {
        loop {
            let rest = &self.src[self.pos.min(self.src.len())..];
            let Some(at) = memchr::memchr3(b'"', b'\\', b'\n', rest) else {
                self.pos = self.src.len();
                return false;
            };
            self.pos += at;
            match self.at(0) {
                b'"' => {
                    self.pos += 1;
                    return true;
                }
                b'\\' => {
                    let known = match self.at(1) {
                        b'\\' | b'\'' | b'"' | b'n' | b't' | b'b' | b'r' | b' ' | b'\n' => true,
                        b'0'..=b'9' => self.digits(2, 2, 10),
                        b'x' => self.digits(2, 2, 16),
                        b'o' => self.at(2) < b'4' && self.digits(2, 3, 8),
                        b'u' => self.at(2) == b'{' && self.digits(3, 1, 16),
                        b'\r' => self.at(2) == b'\n',
                        _ => false,
                    };
                    if code && !known {
                        super::beyond_grammar();
                    }
                    self.pos += 1;
                    if self.pos < self.src.len() {
                        self.skip();
                    }
                    // Not inside of a longer character.
                    while !self.text.is_char_boundary(self.pos.min(self.src.len())) {
                        self.pos += 1;
                    }
                }
                _ => self.skip(),
            }
        }
    }

    /// `{|text|}`, `{sql|text|sql}`, `{%sql id|text|id}`: whether it is closed, or nothing if the
    /// brace opens something else.
    fn quoted(&mut self) -> Option<bool> {
        let mut at = self.pos + 1;
        let byte = |at: usize| self.src.get(at).copied().unwrap_or(0);
        if byte(at) == b'%' {
            at += 1 + usize::from(byte(at + 1) == b'%');
            loop {
                if !starts_name(byte(at)) {
                    return None;
                }
                while starts_name(byte(at)) || byte(at).is_ascii_digit() || byte(at) == b'\'' {
                    at += 1;
                }
                if byte(at) != b'.' {
                    break;
                }
                at += 1;
            }
            while byte(at).is_ascii_whitespace() {
                at += 1;
            }
        }
        let from = at;
        while byte(at).is_ascii_lowercase() || byte(at) == b'_' || byte(at) >= 0x80 {
            at += 1;
        }
        if byte(at) != b'|' {
            return None;
        }
        let end = [b"|", &self.src[from..at], b"}"].concat();
        let found = memchr::memmem::find(&self.src[at + 1..], &end);
        let stop = found.map_or(self.src.len(), |found| at + 1 + found + end.len());
        self.line += memchr::memchr_iter(b'\n', &self.src[self.pos..stop]).count() as u32;
        self.pos = stop;
        Some(found.is_some())
    }

    /// Behind `(*`. Comments hold comments, and texts and characters in them are read as such.
    fn comment(&mut self) -> bool {
        let mut depth = 1usize;
        while self.pos < self.src.len() {
            match self.at(0) {
                b'(' if self.at(1) == b'*' => {
                    depth += 1;
                    self.pos += 2;
                }
                b'*' if self.at(1) == b')' => {
                    depth -= 1;
                    self.pos += 2;
                    if depth == 0 {
                        return true;
                    }
                }
                b'"' => {
                    self.pos += 1;
                    if !self.string(false) {
                        return false;
                    }
                }
                b'{' => match self.quoted() {
                    Some(true) => {}
                    Some(false) => return false,
                    None => self.pos += 1,
                },
                b'\'' if self.at(1) == b'\'' => self.pos += 2,
                b'\'' => match self.character() {
                    Some(length) => {
                        self.line += u32::from(matches!(self.at(1), b'\n' | b'\r'));
                        self.pos += length;
                    }
                    None => self.pos += 1,
                },
                byte if starts_name(byte) => {
                    let ident =
                        |byte: u8| starts_name(byte) || byte.is_ascii_digit() || byte == b'\'';
                    while ident(self.at(0)) {
                        self.pos += 1;
                    }
                }
                _ => self.skip(),
            }
        }
        false
    }

    /// `12`, `1_000L`, `0xfFn`, `1.5e-3`, `0x1p-2`; a letter or digit behind it breaks it.
    fn number(&mut self) {
        let start = self.pos;
        let marks = self.at(1).to_ascii_lowercase();
        let (radix, exponent) = match (self.at(0), marks) {
            (b'0', b'x') => (16, b'p'),
            (b'0', b'o') => (8, 0),
            (b'0', b'b') => (2, 0),
            _ => (10, b'e'),
        };
        let digit = |byte: u8, radix: u32| char::from(byte).is_digit(radix);
        let mut bad = false;
        if radix != 10 {
            self.pos += 2;
            bad = !digit(self.at(0), radix);
        }
        while digit(self.at(0), radix) || self.at(0) == b'_' {
            self.pos += 1;
        }
        if exponent != 0 {
            if self.at(0) == b'.' {
                self.pos += 1;
                while digit(self.at(0), radix) || self.at(0) == b'_' {
                    self.pos += 1;
                }
            }
            if self.at(0).to_ascii_lowercase() == exponent {
                self.pos += 1;
                if matches!(self.at(0), b'+' | b'-') {
                    self.pos += 1;
                }
                bad |= !self.at(0).is_ascii_digit();
                while self.at(0).is_ascii_digit() || self.at(0) == b'_' {
                    self.pos += 1;
                }
            }
        }
        // `12L`, `3n`, `5m` of an extension.
        if matches!(self.at(0), b'g'..=b'z' | b'G'..=b'Z') {
            self.pos += 1;
        }
        bad |= starts_name(self.at(0)) || self.at(0).is_ascii_digit() || self.at(0) == b'\'';
        self.push(Tok::Number, start, self.line, bad);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str) -> Vec<&str> {
        tokens(source)
            .iter()
            .map(|token| &source[token.start as usize..token.end as usize])
            .collect()
    }

    fn is_bad(source: &str) -> bool {
        tokens(source).last().is_some_and(|token| token.bad)
    }

    #[test]
    fn signs_and_texts() {
        for (source, expected) in [
            ("a>>=b|>c", vec!["a", ">>=", "b", "|>", "c"]),
            ("let*x=y", vec!["let*", "x", "=", "y"]),
            ("let%lwt x", vec!["let", "%", "lwt", "x"]),
            ("[|1;2|]", vec!["[|", "1", ";", "2", "|]"]),
            ("[> `A]", vec!["[>", "`", "A", "]"]),
            ("a.%[1]..", vec!["a", ".%", "[", "1", "]", ".."]),
            ("~x:'a' 'b", vec!["~", "x", ":", "'a'", "'", "b"]),
            ("x' '\\'' '\\n'", vec!["x'", "'\\''", "'\\n'"]),
            ("{a|x|b|}|a}y", vec!["{a|x|b|}|a}", "y"]),
            ("{%sql.q |a|}", vec!["{%sql.q |a|}"]),
            ("{<x>}", vec!["{<", "x", ">}"]),
            ("a##b #c", vec!["a", "##", "b", "#", "c"]),
            ("x[@@deriving y]", vec!["x", "[@@", "deriving", "y", "]"]),
            ("!r !=!!s", vec!["!", "r", "!=!!", "s"]),
            ("1.5e-3+0xfL", vec!["1.5e-3", "+", "0xfL"]),
            ("\\#let größe", vec!["\\#let", "größe"]),
            ("a:>b::c:=d", vec!["a", ":>", "b", "::", "c", ":=", "d"]),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn comments_hold_texts_and_comments() {
        for comment in [
            "(* a (* b *) c *)",
            "(* \"*)\" *)",
            "(* '\"' *)",
            "(* {x|*)|x} *)",
            "(* don't '*' *)",
            "(**)",
        ] {
            assert_eq!(texts(&format!("{comment}x")), [comment, "x"]);
        }
        for open in [
            "(* a", "(* \" *)", "(* (* *)", "\"a", "{|a|", "{x|a|y}", "12ab", "0x", "é€",
        ] {
            assert!(is_bad(open), "{open}");
        }
    }

    #[test]
    fn lines_go_on_behind_long_tokens() {
        let lines: Vec<u32> = tokens("a \"\n\\\n\" b (*\n*) c {|\n\n|} d\n# 1 \"x\"\ne")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 1, 3, 3, 4, 4, 6, 7, 8]);
    }

    #[test]
    fn attributes_stand_beside_the_code() {
        let source = "f [@a [1; 2] [@b]] x [@@c]";
        let tokens = tokens(source);
        let stream = stream(source, &tokens).unwrap_or_default();
        assert_eq!(stream.sig.len(), 5);
        assert_eq!(stream.attributes.len(), 1);
        assert_eq!(stream.attributes[0].before, 1);
        assert_eq!(stream.attributes[0].inside.sig.len(), 6);
        assert_eq!(stream.attributes[0].inside.attributes.len(), 1);
        for broken in ["f ]", "f [@a", "f [@a |]"] {
            assert!(
                super::stream(broken, &super::tokens(broken)).is_none(),
                "{broken}"
            );
        }
    }

    /// Cut code ends.
    #[test]
    fn cut_code_ends() {
        let source = "x '\\065' \"é\\é\" {é|a|é} (* 'é' {%a.b |c|} *) 0x1.p-3 [@a [@b]]";
        for (end, _) in source.char_indices() {
            let cut = &source[..end];
            stream(cut, &tokens(cut));
        }
    }
}
