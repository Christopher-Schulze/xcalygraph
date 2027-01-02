//! Tokens of Zig. A sign of several bytes is one token, except `**`: two pointers in a type, a
//! repeated array in an expression. `@name` and `@"any name"` are words, and each line of a
//! `\\text` is a text of its own.

use super::lexer::{Tok, Token};
use crate::extract::operators::Operators;

/// Signs of several bytes, longest first.
static SIGNS: Operators = Operators::new(&[
    "<<|=", "<<=", ">>=", "<<|", "+%=", "+|=", "-%=", "-|=", "*%=", "*|=", "...", "<<", ">>", "<=",
    ">=", "==", "!=", "=>", "->", "||", "++", "+%", "+|", "+=", "-%", "-|", "-=", "*%", "*|", "*=",
    "/=", "%=", "&=", "^=", "|=",
]);

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    tokens: Vec<Token>,
}

/// The tokens of `src` with its comments. An unfinished text, a broken number or escape and a
/// stray byte are `bad` tokens, behind which nothing follows.
pub fn tokens(src: &[u8]) -> Vec<Token> {
    let mut reader = Reader {
        src,
        // Zig and the grammar skip a byte order mark.
        pos: if src.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        },
        line: 1,
        tokens: Vec::with_capacity(src.len() / 4),
    };
    while reader.pos < src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    reader.tokens
}

fn is_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// `1_000`, `0xff`, `0o17`, `0b01`, `2.5e-3`, `0x1.8p4`
fn is_number(text: &str) -> bool {
    let digits = |part: &str, radix: u32| {
        part.starts_with(|ch: char| ch.is_digit(radix))
            && part.ends_with(|ch: char| ch.is_digit(radix))
            && !part.contains("__")
            && part.chars().all(|ch| ch == '_' || ch.is_digit(radix))
    };
    let (body, radix, exponent) = match text.as_bytes() {
        [b'0', b'x', ..] => (&text[2..], 16, ['p', 'P']),
        [b'0', b'o', ..] => return digits(&text[2..], 8),
        [b'0', b'b', ..] => return digits(&text[2..], 2),
        _ => (text, 10, ['e', 'E']),
    };
    let (mantissa, power) = match body.split_once(exponent) {
        Some((mantissa, power)) => (mantissa, Some(power)),
        None => (body, None),
    };
    let power =
        power.is_none_or(|power| digits(power.strip_prefix(['+', '-']).unwrap_or(power), 10));
    power
        && match mantissa.split_once('.') {
            Some((whole, part)) => digits(whole, radix) && digits(part, radix),
            None => digits(mantissa, radix),
        }
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    /// Emits the bytes from `start` to the current place.
    fn push(&mut self, kind: Tok, start: usize, bad: bool) {
        self.pos = self.pos.min(self.src.len());
        self.tokens.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line: self.line,
            bad,
        });
    }

    /// Goes to the end of the line.
    fn rest_of_line(&mut self) {
        self.pos =
            memchr::memchr(b'\n', &self.src[self.pos..]).map_or(self.src.len(), |at| self.pos + at);
    }

    fn token(&mut self) {
        let start = self.pos;
        match self.at(0) {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
            }
            b' ' | b'\t' | b'\r' => self.pos += 1,
            b'/' if self.at(1) == b'/' => {
                self.rest_of_line();
                self.push(Tok::LineComment, start, false);
            }
            b'\\' if self.at(1) == b'\\' => {
                self.rest_of_line();
                self.push(Tok::RawStr, start, false);
            }
            b'"' => {
                self.pos += 1;
                let closed = self.quoted(b'"').is_some();
                self.push(Tok::Str, start, !closed);
            }
            b'\'' => {
                self.pos += 1;
                let single = self.quoted(b'\'') == Some(1);
                self.push(Tok::Rune, start, !single);
            }
            b'@' if self.at(1) == b'"' => {
                self.pos += 2;
                let closed = self.quoted(b'"').is_some();
                self.push(Tok::Word, start, !closed);
            }
            b'@' if is_part(self.at(1)) && !self.at(1).is_ascii_digit() => {
                self.pos += 1;
                self.word(start);
            }
            b'0'..=b'9' => self.number(start),
            byte if is_part(byte) => self.word(start),
            // `row.*= 2` writes through a pointer: the star belongs to the point.
            b'.' if self.at(1) == b'*' => {
                self.pos += 1;
                self.push(Tok::Punct, start, false);
                self.pos += 1;
                self.push(Tok::Punct, start + 1, false);
            }
            byte => {
                let rest = &self.src[start..];
                let sign = SIGNS.first(rest);
                self.pos += match sign {
                    Some(sign) => sign.len(),
                    None if rest.starts_with(b"..") => 2,
                    None => 1,
                };
                self.push(Tok::Punct, start, !byte.is_ascii_punctuation());
            }
        }
    }

    fn word(&mut self, start: usize) {
        while is_part(self.at(0)) {
            self.pos += 1;
        }
        self.push(Tok::Word, start, false);
    }

    /// Goes behind the closing quote and counts the signs in front of it. `None` when the line
    /// ends first or an escape is none.
    fn quoted(&mut self, quote: u8) -> Option<usize> {
        let mut signs = 0;
        loop {
            let byte = *self.src.get(self.pos)?;
            self.pos += 1;
            match byte {
                b'\n' => {
                    self.pos -= 1;
                    return None;
                }
                b'\\' => {
                    self.escape()?;
                    signs += 1;
                }
                _ if byte == quote => return Some(signs),
                // The further bytes of a sign in UTF-8.
                0x80..=0xbf => {}
                _ => signs += 1,
            }
        }
    }

    /// Behind a backslash: `n`, `x41`, `u{1f600}`.
    fn escape(&mut self) -> Option<()> {
        let kind = *self.src.get(self.pos)?;
        self.pos += 1;
        let digits = |from: usize| {
            let rest = self.src.get(from..).unwrap_or_default();
            rest.iter()
                .take_while(|byte| byte.is_ascii_hexdigit())
                .count()
        };
        match kind {
            b'n' | b'r' | b't' | b'\\' | b'\'' | b'"' => Some(()),
            b'x' if digits(self.pos) >= 2 => {
                self.pos += 2;
                Some(())
            }
            b'u' if self.at(0) == b'{' => {
                let count = digits(self.pos + 1);
                let closed = (1..=6).contains(&count) && self.at(count + 1) == b'}';
                self.pos += count + 2;
                closed.then_some(())
            }
            _ => None,
        }
    }

    /// A point belongs to a number when a digit or letter follows: `0..4` starts with `0`.
    fn number(&mut self, start: usize) {
        let hex = self.at(1) == b'x';
        let mut pointed = false;
        loop {
            let byte = self.at(0).to_ascii_lowercase();
            if byte == b'.' && !pointed && is_part(self.at(1)) {
                pointed = true;
            } else if !is_part(byte) {
                break;
            }
            self.pos += 1;
            if byte == if hex { b'p' } else { b'e' } && matches!(self.at(0), b'+' | b'-') {
                self.pos += 1;
            }
        }
        let valid = std::str::from_utf8(&self.src[start..self.pos]).is_ok_and(is_number);
        self.push(Tok::Number, start, !valid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str) -> Vec<&str> {
        tokens(source.as_bytes())
            .iter()
            .map(|token| &source[token.start as usize..token.end as usize])
            .collect()
    }

    fn is_bad(source: &str) -> bool {
        tokens(source.as_bytes())
            .last()
            .is_some_and(|token| token.bad)
    }

    #[test]
    fn signs_words_and_texts() {
        for (source, expected) in [
            ("a: **T", vec!["a", ":", "*", "*", "T"]),
            ("a.*.b.?", vec!["a", ".", "*", ".", "b", ".", "?"]),
            ("a.*=b", vec!["a", ".", "*", "=", "b"]),
            ("x[0..n]", vec!["x", "[", "0", "..", "n", "]"]),
            ("1...3", vec!["1", "...", "3"]),
            ("a <<|= b +% c", vec!["a", "<<|=", "b", "+%", "c"]),
            ("E!T != x", vec!["E", "!", "T", "!=", "x"]),
            ("|*a, b| =>", vec!["|", "*", "a", ",", "b", "|", "=>"]),
            (
                "@import(\"a\\\"b\")",
                vec!["@import", "(", "\"a\\\"b\"", ")"],
            ),
            ("@\"a b\".c", vec!["@\"a b\"", ".", "c"]),
            ("\\\\a \"b\n  \\\\c\n;", vec!["\\\\a \"b", "\\\\c", ";"]),
            ("a /// b\nc//d", vec!["a", "/// b", "c", "//d"]),
            (
                "'\\'' '\\u{1F600}' 'é'",
                vec!["'\\''", "'\\u{1F600}'", "'é'"],
            ),
            ("\u{feff}a", vec!["a"]),
        ] {
            assert_eq!(texts(source), expected, "{source}");
            assert!(!is_bad(source), "{source}");
        }
    }

    #[test]
    fn numbers_are_judged_whole() {
        for number in [
            "0", "1_000", "0xfF_1", "0o17", "0b01", "2.5", "2.5e-3", "1e10", "0x1.8p+4", "0xFp-2",
        ] {
            assert_eq!(texts(number), [number]);
            assert!(!is_bad(number), "{number}");
        }
        for broken in ["1__0", "1_", "0x", "0b2", "3a", "1.a", "1e", "0xG"] {
            assert!(is_bad(broken), "{broken}");
        }
    }

    #[test]
    fn broken_texts_are_marked() {
        for broken in [
            "\"a",
            "\"a\n\"",
            "'ab'",
            "''",
            "'",
            "\"\\q\"",
            "\"\\x4\"",
            "\"\\u{}\"",
            "@\"a",
            "ä",
        ] {
            assert!(is_bad(broken), "{broken}");
        }
    }

    /// Cut code ends.
    #[test]
    fn cut_code_ends() {
        let source = "a.@\"b\" = \"\\u{41}\\x41\" ++ \\\\c\n; // d\n0x1.8p-1 ... '\\n' @as";
        for end in 0..=source.len() {
            tokens(&source.as_bytes()[..end]);
        }
        let lines: Vec<u32> = tokens(b"a\n\\\\b\n// c\nd")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 2, 3, 4]);
    }
}
