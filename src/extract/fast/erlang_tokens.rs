//! Tokens of Erlang: `$"` is a character and opens no text, `16#ff` a number, `'my atom'` a name,
//! and `~b"..."` or `"""` lines are texts.

use super::lexer::{Tok, Token};

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    tokens: Vec<Token>,
}

/// The tokens of `src`, comments included. An unfinished text is a `bad` token.
///
/// Atoms, variables and keywords are words, quoted atoms runes, characters raw texts.
pub fn tokens(src: &[u8]) -> Vec<Token> {
    let mut reader = Reader {
        src,
        pos: 0,
        line: 1,
        tokens: Vec::with_capacity(src.len() / 4),
    };
    while reader.pos < src.len() {
        reader.token();
    }
    reader.tokens
}

fn is_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'@') || byte >= 0x80
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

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

    fn token(&mut self) {
        let (start, line) = (self.pos, self.line);
        match self.at(0) {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
            }
            byte if byte.is_ascii_whitespace() || byte == 0x0b => self.pos += 1,
            b'%' => self.comment(start),
            b'#' if start == 0 && self.at(1) == b'!' => self.comment(start),
            b'"' if self.src[start..].starts_with(b"\"\"\"") && self.lines(start) => {}
            quote @ (b'"' | b'\'') => {
                self.pos += 1;
                let kind = if quote == b'"' { Tok::Str } else { Tok::Rune };
                self.text(kind, start, quote, true);
            }
            b'~' => self.sigil(start),
            b'$' => self.character(start),
            b'0'..=b'9' => self.number(start),
            byte if is_part(byte) && byte != b'@' => {
                while is_part(self.at(0)) {
                    self.pos += 1;
                }
                self.push(Tok::Word, start, line, false);
            }
            _ => {
                self.pos += 1;
                self.push(Tok::Punct, start, line, false);
            }
        }
    }

    fn comment(&mut self, start: usize) {
        while self.pos < self.src.len() && self.at(0) != b'\n' {
            self.pos += 1;
        }
        self.push(Tok::LineComment, start, self.line, false);
    }

    /// The rest of a text up to `close`.
    fn text(&mut self, kind: Tok, start: usize, close: u8, escapes: bool) {
        let line = self.line;
        while self.pos < self.src.len() {
            let byte = self.at(0);
            self.line += u32::from(byte == b'\n');
            self.pos += 1;
            if byte == b'\\' && escapes {
                self.line += u32::from(self.at(0) == b'\n');
                self.pos += 1;
            } else if byte == close {
                return self.push(kind, start, line, false);
            }
        }
        self.push(kind, start, line, true);
    }

    /// `"""` and its lines up to a line that starts with as many quotes.
    fn lines(&mut self, start: usize) -> bool {
        let quotes = self.src[self.pos..]
            .iter()
            .take_while(|byte| **byte == b'"')
            .count();
        let head = self.src[self.pos + quotes..]
            .iter()
            .position(|&byte| byte == b'\n');
        let Some(head) = head.filter(|&length| {
            self.src[self.pos + quotes..][..length]
                .iter()
                .all(u8::is_ascii_whitespace)
        }) else {
            return false;
        };
        let line = self.line;
        self.pos += quotes + head + 1;
        self.line += 1;
        while self.pos < self.src.len() {
            let row = &self.src[self.pos..];
            let blank = row
                .iter()
                .take_while(|byte| matches!(byte, b' ' | b'\t'))
                .count();
            let closing = row[blank..]
                .iter()
                .take_while(|byte| **byte == b'"')
                .count();
            if closing >= quotes {
                self.pos += blank + quotes;
                self.push(Tok::Str, start, line, false);
                return true;
            }
            let length = row
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(row.len());
            self.pos += length + 1;
            self.line += 1;
        }
        self.push(Tok::Str, start, line, true);
        true
    }

    /// `~"text"`, `~b(text)`, `~B[text]`, `~s"""`
    fn sigil(&mut self, start: usize) {
        self.pos += 1;
        let letter = self.at(0);
        let named = matches!(letter, b'b' | b'B' | b's' | b'S');
        self.pos += usize::from(named);
        if self.src[self.pos..].starts_with(b"\"\"\"") && self.lines(start) {
            return;
        }
        let close = match self.at(0) {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            b'<' => b'>',
            same @ (b'/' | b'|' | b'\'' | b'"' | b'`' | b'#') => same,
            _ => {
                self.pos = start + 1;
                return self.push(Tok::Punct, start, self.line, false);
            }
        };
        self.pos += 1;
        self.text(Tok::Str, start, close, !matches!(letter, b'B' | b'S'));
    }

    /// `$a`, `$"`, `$\n`, `$\x{41}`, `$\^c`
    fn character(&mut self, start: usize) {
        self.pos += 1;
        let line = self.line;
        let byte = self.at(0);
        if self.pos >= self.src.len() {
            return self.push(Tok::Punct, start, line, false);
        }
        self.line += u32::from(byte == b'\n');
        self.pos += 1;
        if byte == b'\\' {
            let escaped = self.at(0);
            self.line += u32::from(escaped == b'\n');
            self.pos += 1;
            match escaped {
                b'x' if self.at(0) == b'{' => {
                    while self.pos < self.src.len() && self.at(0) != b'}' && self.at(0) != b'\n' {
                        self.pos += 1;
                    }
                    self.pos += 1;
                }
                b'x' => {
                    while self.at(0).is_ascii_hexdigit() {
                        self.pos += 1;
                    }
                }
                b'^' => self.pos += 1,
                b'0'..=b'7' => {
                    for _ in 0..2 {
                        self.pos += usize::from(matches!(self.at(0), b'0'..=b'7'));
                    }
                }
                _ => {}
            }
        } else if byte >= 0xc0 {
            while self.at(0) & 0xc0 == 0x80 {
                self.pos += 1;
            }
        }
        self.push(Tok::RawStr, start, line, false);
    }

    /// `1_000`, `16#ff`, `2.5e-3`
    fn number(&mut self, start: usize) {
        let digits = |reader: &mut Self, based: bool| {
            while reader.at(0).is_ascii_digit()
                || based && reader.at(0).is_ascii_alphabetic()
                || reader.at(0) == b'_' && reader.at(1).is_ascii_alphanumeric()
            {
                reader.pos += 1;
            }
        };
        digits(self, false);
        let based = self.at(0) == b'#' && self.at(1).is_ascii_alphanumeric();
        if based {
            self.pos += 1;
            digits(self, true);
        }
        if self.at(0) == b'.'
            && (self.at(1).is_ascii_digit() || based && self.at(1).is_ascii_hexdigit())
        {
            self.pos += 1;
            digits(self, based);
            self.pos += usize::from(based && self.at(0) == b'#');
            let signed = usize::from(matches!(self.at(1), b'+' | b'-'));
            if matches!(self.at(0), b'e' | b'E') && self.at(1 + signed).is_ascii_digit() {
                self.pos += 1 + signed;
                digits(self, false);
            }
        }
        self.push(Tok::Number, start, self.line, false);
    }
}

#[cfg(test)]
mod tests {
    use super::tokens;

    #[test]
    fn signs_and_texts_are_told_apart() {
        for (source, expected) in [
            (
                "$\" $\\n $\\x{41} $'",
                vec!["$\"", "$\\n", "$\\x{41}", "$'"],
            ),
            ("[$\\\\, $%]", vec!["[", "$\\\\", ",", "$%", "]"]),
            ("16#fF + 1_0.5e-3", vec!["16#fF", "+", "1_0.5e-3"]),
            ("X#r.a", vec!["X", "#", "r", ".", "a"]),
            ("'a b'@c", vec!["'a b'", "@", "c"]),
            ("~b\"a\\\"b\" ~B[c\\]", vec!["~b\"a\\\"b\"", "~B[c\\]"]),
            (
                "\"\"\"\n a\"b\n \"\"\".",
                vec!["\"\"\"\n a\"b\n \"\"\"", "."],
            ),
            ("\"\" \"a\"", vec!["\"\"", "\"a\""]),
        ] {
            let found: Vec<&str> = tokens(source.as_bytes())
                .iter()
                .map(|token| &source[token.start as usize..token.end as usize])
                .collect();
            assert_eq!(found, expected, "{source}");
        }
        assert!(tokens(b"\"a").last().is_some_and(|token| token.bad));
        assert!(tokens(b"\"\"\"\na").last().is_some_and(|token| token.bad));
    }
}
