//! Tokens of R 4. A line break ends an expression unless a bracket is open, which only the reader
//! knows, so every token says whether one stands in front of it.

use super::lexer::{Tok, Token};
use crate::extract::operators::Operators;

/// Signs of several bytes, longest first.
static SIGNS: Operators = Operators::new(&[
    "<<-", "->>", ":::", "<-", "->", "<=", ">=", "==", "!=", "&&", "||", "|>", "::", ":=", "**",
    "[[",
]);

struct Reader<'a> {
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    line: u32,
    tokens: Vec<Token>,
}

/// The tokens of `text` with its comments. An unfinished text, an unknown escape and a stray byte
/// are `bad` tokens, behind which nothing follows.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut reader = Reader {
        src: text.as_bytes(),
        text,
        pos: first_byte(text),
        line: 1,
        tokens: Vec::with_capacity(text.len() / 4),
    };
    while reader.pos < reader.src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    reader.tokens
}

/// Behind the byte order mark.
fn first_byte(text: &str) -> usize {
    if text.starts_with('\u{feff}') { 3 } else { 0 }
}

/// Bytes in front of the content of a text: `"`, `r"---(`.
pub fn front(text: &str) -> usize {
    if text.starts_with(['r', 'R']) {
        text.find(['(', '[', '{']).map_or(1, |at| at + 1)
    } else {
        1
    }
}

/// What stands between the quotes of a text, `r"---(a)---"` included.
pub fn content(text: &str) -> &str {
    let edge = front(text);
    // The `r` of a raw text has no counterpart behind it.
    let behind = if edge > 1 { edge - 1 } else { 1 };
    text.get(edge..text.len().saturating_sub(behind))
        .unwrap_or_default()
}

fn is_letter(ch: char) -> bool {
    ch.is_alphabetic() || ch == '.'
}

fn is_part(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '.') || ('\u{300}'..'\u{370}').contains(&ch)
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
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

    fn token(&mut self) {
        let (start, line) = (self.pos, self.line);
        match self.at(0) {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
            }
            b' ' | b'\t' | b'\r' | 0x0c => self.pos += 1,
            b'#' => {
                let rest = &self.src[start..];
                self.pos += memchr::memchr2(b'\n', b'\r', rest).unwrap_or(rest.len());
                self.push(Tok::LineComment, start, line, false);
            }
            b'"' | b'\'' => {
                let closed = self.quoted();
                self.push(Tok::Str, start, line, !closed);
            }
            b'`' => {
                let closed = self.quoted() && self.pos - start > 2;
                self.push(Tok::Word, start, line, !closed);
            }
            b'r' | b'R' if matches!(self.at(1), b'"' | b'\'') => {
                let closed = self.raw();
                self.push(Tok::RawStr, start, line, !closed);
            }
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            b'%' => {
                let rest = &self.src[start + 1..];
                let end = memchr::memchr2(b'%', b'\n', rest).filter(|&at| rest[at] == b'%');
                self.pos += end.map_or(1, |at| at + 2);
                self.push(Tok::Punct, start, line, end.is_none());
            }
            // `_` alone stands for the value of a pipe.
            b'_' => {
                self.pos += 1;
                let bad = self.text[self.pos..].starts_with(is_part);
                self.push(Tok::Word, start, line, bad);
            }
            byte if byte.is_ascii_alphabetic() || byte == b'.' || byte >= 0x80 => self.word(),
            byte => {
                let rest = &self.src[start..];
                let sign = SIGNS.first(rest);
                self.pos += sign.map_or(1, str::len);
                let known = matches!(
                    byte,
                    b'(' | b')'
                        | b'['
                        | b']'
                        | b'{'
                        | b'}'
                        | b','
                        | b';'
                        | b'+'
                        | b'-'
                        | b'*'
                        | b'/'
                        | b'^'
                        | b'<'
                        | b'>'
                        | b'='
                        | b'!'
                        | b'&'
                        | b'|'
                        | b'~'
                        | b'?'
                        | b':'
                        | b'$'
                        | b'@'
                        | b'\\'
                );
                self.push(Tok::Punct, start, line, !known);
            }
        }
    }

    fn word(&mut self) {
        let start = self.pos;
        for ch in self.text[start..].chars() {
            if !is_part(ch) || self.pos == start && !is_letter(ch) {
                break;
            }
            self.pos += ch.len_utf8();
        }
        let bad = self.pos == start;
        if bad {
            self.pos += self.text[start..].chars().next().map_or(1, char::len_utf8);
        }
        self.push(Tok::Word, start, self.line, bad);
    }

    /// `"text"`, `'text'` and names in backticks, with the escapes that R knows.
    fn quoted(&mut self) -> bool {
        let quote = self.at(0);
        self.pos += 1;
        while self.pos < self.src.len() {
            let byte = self.at(0);
            self.pos += 1;
            if byte == quote {
                return true;
            }
            self.line += u32::from(byte == b'\n');
            if byte == b'\\' && !self.escape() {
                return false;
            }
        }
        false
    }

    /// Behind a backslash.
    fn escape(&mut self) -> bool {
        let byte = self.at(0);
        self.pos += 1;
        match byte {
            b'\n' => {
                self.line += 1;
                true
            }
            b'a'
            | b'b'
            | b'f'
            | b'n'
            | b'r'
            | b't'
            | b'v'
            | b'\\'
            | b'"'
            | b'\''
            | b'`'
            | b' '
            | b'0'..=b'7' => true,
            b'x' => self.digits(2),
            b'u' | b'U' => {
                let most = if byte == b'u' { 4 } else { 8 };
                let braced = self.at(0) == b'{';
                self.pos += usize::from(braced);
                let known = self.digits(most);
                if braced {
                    self.pos += 1;
                    return known && self.src.get(self.pos - 1) == Some(&b'}');
                }
                known
            }
            _ => false,
        }
    }

    /// One to `most` hexadecimal digits.
    fn digits(&mut self, most: usize) -> bool {
        let start = self.pos;
        while self.pos - start < most && self.at(0).is_ascii_hexdigit() {
            self.pos += 1;
        }
        self.pos > start
    }

    /// `r"(text)"`, `R'--[text]--'`
    fn raw(&mut self) -> bool {
        let quote = self.at(1);
        let mut at = self.pos + 2;
        while self.src.get(at) == Some(&b'-') {
            at += 1;
        }
        let dashes = &self.src[self.pos + 2..at];
        let close = match self.src.get(at) {
            Some(b'(') => b')',
            Some(b'[') => b']',
            Some(b'{') => b'}',
            _ => return false,
        };
        let end = [&[close][..], dashes, &[quote][..]].concat();
        let found = memchr::memmem::find(&self.src[at + 1..], &end);
        let stop = found.map_or(self.src.len(), |found| at + 1 + found + end.len());
        self.line += memchr::memchr_iter(b'\n', &self.src[self.pos..stop]).count() as u32;
        self.pos = stop;
        found.is_some()
    }

    /// `12`, `.5e-3`, `1e5L`, `0x1fL`, `0x1p3`, `2i`
    fn number(&mut self) {
        let start = self.pos;
        let hex = self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X');
        let mut bad = false;
        if hex {
            self.pos += 2;
            let from = self.pos;
            while self.at(0).is_ascii_hexdigit() || self.at(0) == b'.' {
                self.pos += 1;
            }
            bad = self.pos == from;
        } else {
            while self.at(0).is_ascii_digit() {
                self.pos += 1;
            }
            if self.at(0) == b'.' {
                self.pos += 1;
                while self.at(0).is_ascii_digit() {
                    self.pos += 1;
                }
            }
        }
        let exponent = if hex { b'p' } else { b'e' };
        if self.at(0).to_ascii_lowercase() == exponent {
            self.pos += 1;
            if matches!(self.at(0), b'+' | b'-') {
                self.pos += 1;
            }
            bad |= !self.at(0).is_ascii_digit();
            while self.at(0).is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.at(0), b'L' | b'i') {
            self.pos += 1;
        }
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
            ("a<-b<<-c", vec!["a", "<-", "b", "<<-", "c"]),
            ("a->b->>c", vec!["a", "->", "b", "->>", "c"]),
            ("x[[1]][2]", vec!["x", "[[", "1", "]", "]", "[", "2", "]"]),
            ("a %in% b %% c", vec!["a", "%in%", "b", "%%", "c"]),
            ("a::b:::c:=d", vec!["a", "::", "b", ":::", "c", ":=", "d"]),
            ("x|>f()||y", vec!["x", "|>", "f", "(", ")", "||", "y"]),
            ("\\(x)x^2", vec!["\\", "(", "x", ")", "x", "^", "2"]),
            ("r\"(a\"b)\"c", vec!["r\"(a\"b)\"", "c"]),
            ("R'-[a]'b]-'", vec!["R'-[a]'b]-'"]),
            ("`a b`$.c", vec!["`a b`", "$", ".c"]),
            (".5e-3+0x1fL", vec![".5e-3", "+", "0x1fL"]),
            ("...,..1", vec!["...", ",", "..1"]),
            ("a#b\nc", vec!["a", "#b", "c"]),
            ("größe_1", vec!["größe_1"]),
            ("\u{feff}a", vec!["a"]),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn broken_tokens_are_marked() {
        for broken in [
            "\"a",
            "'a\\d'",
            "'\\x'",
            "\"\\u{12\"",
            "``",
            "r\"(a\"",
            "r\"a\"",
            "%in",
            "%a\n%",
            "0x",
            "1e",
            "_a",
            "€",
        ] {
            assert!(is_bad(broken), "{broken}");
        }
        for whole in ["'\\x4'", "\"\\u{12}\\U0001F600\\0\"", "\"a\n\\\nb\"", "_"] {
            assert!(!is_bad(whole), "{whole}");
        }
    }

    #[test]
    fn content_loses_its_marks() {
        assert_eq!(content("\"a.b\""), "a.b");
        assert_eq!(content("''"), "");
        assert_eq!(content("r\"(a)\""), "a");
        assert_eq!(content("R'--[a]--'"), "a");
    }

    /// Cut code ends.
    #[test]
    fn cut_code_ends() {
        let source = "x <- r\"-(é)-\" %é% '\\u{e9}é' `é` 0x1p-3 # é";
        for (end, _) in source.char_indices() {
            tokens(&source[..end]);
        }
    }
}
