//! Tokens of Solidity 0.4 to 0.8 and of the Yul inside of `assembly { .. }`.

use super::lexer::{Tok, Token};
use super::tree::{Extra, Tokens};
use crate::extract::operators::Operators;

/// Signs of several bytes, longest first.
static SIGNS: Operators = Operators::new(&[
    ">>>=", "<<=", ">>=", ">>>", "=>", "==", "!=", "<=", ">=", "&&", "||", "++", "--", "+=", "-=",
    "*=", "/=", "%=", "^=", "&=", "|=", "<<", ">>", "**", "->", ":=",
]);

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    tokens: Tokens,
    bad: bool,
}

/// The tokens of `src`. An unfinished text or comment, a broken number or escape and a stray byte
/// are `bad` tokens, behind which nothing follows.
pub fn tokens(src: &[u8]) -> Tokens {
    let mut reader = Reader {
        src,
        pos: if src.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        },
        line: 1,
        tokens: Tokens {
            toks: Vec::with_capacity(src.len() / 4),
            extras: Vec::new(),
        },
        bad: false,
    };
    while reader.pos < src.len() && !reader.bad {
        reader.token();
    }
    reader.tokens
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_part(byte: u8) -> bool {
    is_start(byte) || byte.is_ascii_digit()
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    fn push(&mut self, kind: Tok, start: usize, line: u32, bad: bool) {
        self.bad |= bad;
        self.tokens.toks.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            bad,
        });
    }

    fn token(&mut self) {
        let start = self.pos;
        match self.at(0) {
            b'\n' => {
                self.line += 1;
                self.pos += 1;
            }
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
            b'/' if matches!(self.at(1), b'/' | b'*') => self.comment(),
            b'"' | b'\'' => self.quoted(start, false),
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            byte if is_start(byte) => {
                while is_part(self.at(0)) {
                    self.pos += 1;
                }
                let quote = matches!(self.at(0), b'"' | b'\'');
                match &self.src[start..self.pos] {
                    b"hex" if quote => self.hexadecimal(start),
                    b"unicode" if quote => self.quoted(start, true),
                    _ => self.push(Tok::Word, start, self.line, false),
                }
            }
            byte => {
                let rest = &self.src[start..];
                // Blanks that the grammar skips between the tokens.
                let blanks: [&[u8]; 4] = [
                    b"\xc2\xa0",
                    b"\xe2\x80\x8b",
                    b"\xe2\x81\xa0",
                    b"\xef\xbb\xbf",
                ];
                if let Some(blank) = blanks.iter().find(|blank| rest.starts_with(blank)) {
                    self.pos += blank.len();
                    return;
                }
                let sign = SIGNS.first(rest);
                self.pos += sign.map_or(1, str::len);
                let known = b"(){}[];,.:?=<>+-*/%&|^!~".contains(&byte);
                self.push(Tok::Punct, start, self.line, !known);
            }
        }
    }

    fn comment(&mut self) {
        let (start, line) = (self.pos, self.line);
        let rest = &self.src[start + 2..];
        if self.at(1) == b'/' {
            let length = memchr::memchr2(b'\n', b'\r', rest).unwrap_or(rest.len());
            self.pos = start + 2 + length;
        } else {
            let Some(length) = memchr::memmem::find(rest, b"*/") else {
                self.pos = self.src.len();
                return self.push(Tok::BlockComment, start, line, true);
            };
            self.line += memchr::memchr_iter(b'\n', &rest[..length]).count() as u32;
            self.pos = start + 2 + length + 2;
        }
        self.tokens.extras.push(Extra {
            kind: "comment",
            start: start as u32,
            end: self.pos as u32,
            line,
        });
    }

    /// `"text"`, `'text'` and `unicode"text"`, from the quote on; only a backslash takes a line
    /// break in.
    fn quoted(&mut self, start: usize, unicode: bool) {
        let (line, quote) = (self.line, self.at(0));
        self.pos += 1;
        loop {
            match self.at(0) {
                byte if byte == quote => {
                    self.pos += 1;
                    let kind = if unicode { Tok::RawStr } else { Tok::Str };
                    return self.push(kind, start, line, false);
                }
                b'\\' => {
                    if !self.escape() {
                        return self.push(Tok::Str, start, line, true);
                    }
                    // The grammar knows no escapes there.
                    if unicode {
                        super::beyond_grammar();
                    }
                }
                b'\n' | b'\r' => return self.push(Tok::Str, start, line, true),
                _ if self.pos >= self.src.len() => {
                    return self.push(Tok::Str, start, line, true);
                }
                _ => self.pos += 1,
            }
        }
    }

    /// Behind a backslash; false for what is no escape of the language.
    fn escape(&mut self) -> bool {
        let digits = |from: usize, count: usize| {
            let digits = self.src.get(self.pos + from..self.pos + from + count);
            digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
        };
        let length = match self.at(1) {
            b'n' | b'r' | b't' | b'b' | b'f' | b'v' | b'\\' | b'\'' | b'"' => 2,
            b'\n' => 2,
            b'\r' if self.at(2) == b'\n' => 3,
            b'x' if digits(2, 2) => 4,
            b'u' if digits(2, 4) => 6,
            _ => return false,
        };
        self.line += u32::from(self.src[self.pos + length - 1] == b'\n');
        self.pos += length;
        true
    }

    /// `hex"00_ff"`, from the quote on.
    fn hexadecimal(&mut self, start: usize) {
        let quote = self.at(0);
        self.pos += 1;
        let first = self.pos;
        while self.at(0) != quote {
            if self.at(0) == b'_' && self.pos > first {
                self.pos += 1;
            }
            if !(self.at(0).is_ascii_hexdigit() && self.at(1).is_ascii_hexdigit()) {
                return self.push(Tok::RawStr, start, self.line, true);
            }
            self.pos += 2;
        }
        self.pos += 1;
        self.push(Tok::RawStr, start, self.line, false);
    }

    fn digits(&mut self) {
        while self.at(0).is_ascii_digit() || self.at(0) == b'_' {
            self.pos += 1;
        }
    }

    /// `12`, `1_000`, `.5`, `2.5e-3`, `0xff_00`
    fn number(&mut self) {
        let start = self.pos;
        if self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X') {
            self.pos += 2;
            while self.at(0).is_ascii_hexdigit() || self.at(0) == b'_' {
                self.pos += 1;
            }
            let digits = &self.src[start + 2..self.pos];
            let bad = digits.is_empty()
                || digits.starts_with(b"_")
                || digits.windows(2).any(|pair| pair == b"__")
                || is_part(self.at(0));
            return self.push(Tok::Number, start, self.line, bad);
        }
        self.digits();
        if self.at(0) == b'.' && self.at(1).is_ascii_digit() {
            self.pos += 1;
            self.digits();
        }
        if matches!(self.at(0), b'e' | b'E') {
            let sign = usize::from(self.at(1) == b'-');
            if self.at(1 + sign).is_ascii_digit() {
                self.pos += 1 + sign;
                self.digits();
            }
        }
        self.push(Tok::Number, start, self.line, is_part(self.at(0)));
    }
}
