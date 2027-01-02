//! Tokens of Lua 5.1 to 5.5, LuaJIT and Luau. A sign of several bytes is one token, except those
//! that start with `<` or `>`: `Map<string, Array<number>>= rows` closes two lists of types, so
//! the reader joins these itself.
//!
//! A Luau text with `{..}` in it is cut there: the first part ends with `{`, the tokens of the
//! expression follow, and the next part starts with `}`.

use super::lexer::{Tok, Token};
use crate::extract::operators::Operators;

/// Signs of several bytes, longest first.
static SIGNS: Operators = Operators::new(&[
    "...", "..=", "//=", "..", "==", "~=", "::", "//", "+=", "-=", "*=", "/=", "%=", "^=", "->",
]);

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    /// Open braces in each open expression of a Luau text.
    braces: Vec<u32>,
    tokens: Vec<Token>,
}

/// The tokens of `src` with its comments; a first line that starts with `#` is none. An unfinished
/// text or comment, a broken number and a stray byte are `bad` tokens, behind which nothing
/// follows.
pub fn tokens(src: &[u8]) -> Vec<Token> {
    let mut reader = Reader {
        src,
        pos: first_byte(src),
        line: 1,
        braces: Vec::new(),
        tokens: Vec::with_capacity(src.len() / 4),
    };
    if reader.at(0) == b'#' {
        reader.pos += memchr::memchr(b'\n', &src[reader.pos..]).unwrap_or(src.len() - reader.pos);
    }
    while reader.pos < src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    if !reader.braces.is_empty()
        && let Some(last) = reader.tokens.last_mut()
    {
        last.bad = true;
    }
    reader.tokens
}

/// Behind the byte order mark, which Lua and the grammar skip.
pub fn first_byte(src: &[u8]) -> usize {
    if src.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    }
}

/// What stands between the quotes or brackets of a text token.
pub fn content(text: &str) -> &str {
    let edge = match text.strip_prefix('[') {
        Some(rest) => rest.len() - rest.trim_start_matches('=').len() + 2,
        None => 1,
    };
    text.get(edge..text.len().saturating_sub(edge))
        .unwrap_or_default()
}

fn is_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// `12`, `.5e-3`, `0xA.8p1`, `0b01`, `7ULL`, `2i`, `1_000`: whether it is a number, and whether the
/// grammar knows its form.
fn number_form(text: &str) -> (bool, bool) {
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        return (true, true);
    }
    let plain;
    let (digits, separated) = if text.contains('_') {
        plain = text.replace('_', "");
        (plain.as_str(), true)
    } else {
        (text, false)
    };
    let lower = digits.to_ascii_lowercase();
    let (body, radix, exponent) = if let Some(body) = lower.strip_prefix("0x") {
        (body, 16, 'p')
    } else if let Some(body) = lower.strip_prefix("0b") {
        (body, 2, '\0')
    } else {
        (lower.as_str(), 10, 'e')
    };
    let whole = |part: &str| !part.is_empty() && part.chars().all(|ch| ch.is_digit(radix));
    if let Some(long) = body.strip_suffix("ll") {
        let suffix = &digits[digits.len() - 2..];
        let unsigned = long.strip_suffix('u');
        let written = unsigned.is_none() || digits[..digits.len() - 2].ends_with('U');
        return (
            whole(unsigned.unwrap_or(long)),
            suffix == "LL" && written && !separated,
        );
    }
    let body = body.strip_suffix('i').unwrap_or(body);
    let (mantissa, power) = match body.split_once(exponent) {
        Some((mantissa, power)) => (mantissa, Some(power)),
        None => (body, None),
    };
    let power = power.is_none_or(|power| {
        let power = power.strip_prefix(['+', '-']).unwrap_or(power);
        !power.is_empty() && power.bytes().all(|byte| byte.is_ascii_digit())
    });
    let mantissa = match mantissa.split_once('.') {
        Some(_) if radix == 2 => false,
        Some((front, back)) => {
            (whole(front) || front.is_empty())
                && (whole(back) || back.is_empty())
                && mantissa.len() > 1
        }
        None => whole(mantissa),
    };
    (mantissa && power, !separated)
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
        let start = self.pos;
        match self.at(0) {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
            }
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
            b'-' if self.at(1) == b'-' => self.comment(),
            b'"' | b'\'' => self.quoted(),
            b'`' => {
                super::beyond_grammar();
                self.pos += 1;
                self.part(start);
            }
            b'[' if matches!(self.at(1), b'[' | b'=') => {
                let line = self.line;
                let closed = self.long();
                self.push(Tok::RawStr, start, line, !closed);
            }
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            byte if is_part(byte) => self.word(),
            byte => {
                if byte == b'}' && self.braces.last() == Some(&0) {
                    self.braces.pop();
                    self.pos += 1;
                    return self.part(start);
                }
                if let Some(depth) = self.braces.last_mut() {
                    match byte {
                        b'{' => *depth += 1,
                        b'}' => *depth -= 1,
                        _ => {}
                    }
                }
                let rest = &self.src[start..];
                let length = if matches!(self.at(1), b'.' | b'=' | b':' | b'/' | b'>') {
                    let sign = SIGNS.first(rest);
                    sign.map_or(1, str::len)
                } else {
                    1
                };
                self.pos += length;
                self.push(Tok::Punct, start, self.line, !byte.is_ascii_graphic());
            }
        }
    }

    /// `-- text`, `--[[ text ]]`, `--[==[ text ]==]`
    fn comment(&mut self) {
        let (start, line) = (self.pos, self.line);
        self.pos += 2;
        let text = self.pos;
        if self.at(0) == b'[' {
            let level = self.src[text + 1..]
                .iter()
                .take_while(|byte| **byte == b'=')
                .count();
            if self.at(level + 1) == b'[' {
                let closed = self.long();
                return self.push(Tok::BlockComment, start, line, !closed);
            }
        }
        self.pos =
            memchr::memchr2(b'\n', b'\r', &self.src[text..]).map_or(self.src.len(), |at| text + at);
        self.push(Tok::LineComment, start, line, false);
    }

    /// `[[ text ]]`, `[==[ text ]==]` at the current place; false when it does not open or close.
    fn long(&mut self) -> bool {
        self.pos += 1;
        let mut level = 0;
        while self.at(level) == b'=' {
            level += 1;
        }
        self.pos += level;
        if self.at(0) != b'[' {
            return false;
        }
        self.pos += 1;
        while let Some(at) = memchr::memchr2(b']', b'\n', &self.src[self.pos..]) {
            self.pos += at + 1;
            if self.src[self.pos - 1] == b'\n' {
                self.line += 1;
                continue;
            }
            let marks = self.src[self.pos..]
                .iter()
                .take_while(|byte| **byte == b'=')
                .count();
            if marks == level && self.at(level) == b']' {
                self.pos += level + 1;
                return true;
            }
        }
        self.pos = self.src.len();
        false
    }

    /// `"text"` and `'text'`; only an escape can take a line break in.
    fn quoted(&mut self) {
        let (start, line, quote) = (self.pos, self.line, self.at(0));
        self.pos += 1;
        loop {
            match self.at(0) {
                byte if byte == quote => {
                    self.pos += 1;
                    return self.push(Tok::Str, start, line, false);
                }
                b'\\' => self.escape(),
                b'\n' | b'\r' => return self.push(Tok::Str, start, line, true),
                _ if self.pos >= self.src.len() => {
                    return self.push(Tok::Str, start, line, true);
                }
                _ => self.pos += 1,
            }
        }
    }

    /// Behind a backslash. Lua 5.1 takes any byte there, the grammar only the known ones.
    fn escape(&mut self) {
        let hex = |byte: u8| byte.is_ascii_hexdigit();
        self.pos += 2;
        match self.src.get(self.pos - 1).copied() {
            Some(b'\n') => self.line += 1,
            Some(b'\r') => {
                super::beyond_grammar();
                if self.at(0) == b'\n' {
                    self.pos += 1;
                    self.line += 1;
                }
            }
            Some(b'a' | b'b' | b'f' | b'n' | b'r' | b't' | b'v' | b'\\' | b'\'' | b'"') => {}
            Some(b'z') => {
                while self.at(0).is_ascii_whitespace() || self.at(0) == 0x0b {
                    self.line += u32::from(self.at(0) == b'\n');
                    self.pos += 1;
                }
            }
            Some(b'0'..=b'9') => {}
            Some(b'x') if hex(self.at(0)) && hex(self.at(1)) => self.pos += 2,
            Some(b'u') if self.at(0) == b'{' && hex(self.at(1)) => {
                let digits = self.src[self.pos + 1..]
                    .iter()
                    .take_while(|byte| hex(**byte))
                    .count();
                if self.at(digits + 1) == b'}' {
                    self.pos += digits + 2;
                } else {
                    super::beyond_grammar();
                }
            }
            Some(_) => super::beyond_grammar(),
            None => {}
        }
    }

    /// The part of a Luau text up to its end or to the next `{`.
    fn part(&mut self, start: usize) {
        let line = self.line;
        loop {
            match self.at(0) {
                b'`' => {
                    self.pos += 1;
                    return self.push(Tok::Str, start, line, false);
                }
                b'{' => {
                    self.pos += 1;
                    self.braces.push(0);
                    return self.push(Tok::Str, start, line, false);
                }
                b'\\' => {
                    self.line += u32::from(self.at(1) == b'\n');
                    self.pos += 2;
                }
                b'\n' => return self.push(Tok::Str, start, line, true),
                _ if self.pos >= self.src.len() => {
                    return self.push(Tok::Str, start, line, true);
                }
                _ => self.pos += 1,
            }
        }
    }

    /// Lua takes every letter, digit, point and the sign of an exponent into a number, then judges
    /// it: `1..2` is no number.
    fn number(&mut self) {
        let start = self.pos;
        let hex = self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X');
        while is_part(self.at(0)) || self.at(0) == b'.' {
            let byte = self.at(0).to_ascii_lowercase();
            self.pos += 1;
            if byte == if hex { b'p' } else { b'e' } && matches!(self.at(0), b'+' | b'-') {
                self.pos += 1;
            }
        }
        let (valid, known) =
            std::str::from_utf8(&self.src[start..self.pos]).map_or((false, true), number_form);
        if valid && !known {
            super::beyond_grammar();
        }
        self.push(Tok::Number, start, self.line, !valid);
    }

    /// LuaJIT takes every byte above ASCII for a letter.
    fn word(&mut self) {
        let start = self.pos;
        while is_part(self.at(0)) {
            self.pos += 1;
        }
        let word = &self.src[start..self.pos];
        let bad = !word.is_ascii()
            && !std::str::from_utf8(word)
                .is_ok_and(|word| !word.contains(|ch: char| ch.is_whitespace() || ch.is_control()));
        self.push(Tok::Word, start, self.line, bad);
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
    fn signs_and_texts() {
        for (source, expected) in [
            ("a//b~=c..d", vec!["a", "//", "b", "~=", "c", "..", "d"]),
            (
                "a>=b>>c<d",
                vec!["a", ">", "=", "b", ">", ">", "c", "<", "d"],
            ),
            ("f[[x]]", vec!["f", "[[x]]"]),
            ("t[a[1]]", vec!["t", "[", "a", "[", "1", "]", "]"]),
            ("[==[ ]] ]=] ]==]x", vec!["[==[ ]] ]=] ]==]", "x"]),
            ("--[=[ a\n]] ]=]b", vec!["--[=[ a\n]] ]=]", "b"]),
            ("--[=a\nb", vec!["--[=a", "b"]),
            ("--a\r\nb", vec!["--a", "b"]),
            (r#""a\"b" 'c'"#, vec![r#""a\"b""#, "'c'"]),
            ("\"a\\z \n b\"c", vec!["\"a\\z \n b\"", "c"]),
            ("::a::", vec!["::", "a", "::"]),
            ("f(...)", vec!["f", "(", "...", ")"]),
            ("x..=1", vec!["x", "..=", "1"]),
            ("#!/usr/bin/lua\nx", vec!["x"]),
            ("\u{feff}# x\ny", vec!["y"]),
            ("`a{b{1}}c`d", vec!["`a{", "b", "{", "1", "}", "}c`", "d"]),
            ("größe=1", vec!["größe", "=", "1"]),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn numbers_are_judged_whole() {
        for number in [
            "0", "12", "3.", ".5", "3.5e-7", "0xfF", "0xA.8p+1", "0x.1", "1LL", "0x1fULL", "1ull",
            "2i", "0b101", "1_000", "0x1e",
        ] {
            assert_eq!(texts(number), [number]);
            assert!(!is_bad(number), "{number}");
        }
        for broken in ["1..2", "3a", "0x", "1e", "1e+", "0b2", "1.2.3", "0b1.0"] {
            assert!(is_bad(broken), "{broken}");
        }
        assert_eq!(texts("0x1e+1"), ["0x1e", "+", "1"]);
    }

    #[test]
    fn lines_go_on_behind_long_texts() {
        let lines: Vec<u32> = tokens(b"a [[\n\n]] b --[[\n]] c \"\\\n\" d")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 1, 3, 3, 4, 4, 5]);
    }

    #[test]
    fn content_loses_its_marks() {
        assert_eq!(content("\"a.b\""), "a.b");
        assert_eq!(content("''"), "");
        assert_eq!(content("[[a]]"), "a");
        assert_eq!(content("[==[a]]]==]"), "a]]");
    }

    /// Cut code ends, and a text that is not closed is marked.
    #[test]
    fn cut_code_ends() {
        let source = "x = \"a\\u{41}\" .. [=[ b ]=] --[[ c ]]\n`d{e}` 0x1p-2 '\\x41\\\n'";
        for end in 0..=source.len() {
            tokens(&source.as_bytes()[..end]);
        }
        for open in [
            "\"a", "\"a\\", "'a\n'", "[[a]", "[=a", "--[[ a", "`a{", "`a{b", "`a",
        ] {
            assert!(is_bad(open), "{open}");
        }
    }
}
