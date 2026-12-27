//! Tokens of Dart. A text with `${..}` in it is cut there: the first part ends with `${`, the
//! tokens of the expression follow, and the next part starts with `}`. `$name` stays inside its
//! part. Signs are one token each (`?..`, `~/=`), but `>` always stands alone, since
//! `List<List<int>>` closes two lists; the parser puts `>>` and `>=` together.

use super::lexer::{Tok, Token};

/// Signs of more than one byte, longest first.
const SIGNS: [&[u8]; 27] = [
    b"...?", b"...", b"?..", b"??=", b"~/=", b"<<=", b"~/", b"..", b"?.", b"??", b"=>", b"==",
    b"!=", b"<=", b"<<", b"&&", b"||", b"++", b"--", b"+=", b"-=", b"*=", b"/=", b"%=", b"&=",
    b"|=", b"^=",
];

/// A text that is open.
#[derive(Clone, Copy)]
struct Text {
    quote: u8,
    triple: bool,
    /// Open braces in the expression that is being read.
    braces: u32,
}

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    /// Texts whose `${..}` is being read, outermost first.
    texts: Vec<Text>,
    tokens: Vec<Token>,
}

/// The tokens of `src`, comments included. What the language does not know ends the list with a
/// `bad` token.
pub fn tokens(src: &[u8]) -> Vec<Token> {
    let mut reader = Reader {
        src,
        pos: 0,
        line: 1,
        texts: Vec::new(),
        tokens: Vec::with_capacity(src.len() / 5),
    };
    while reader.pos < src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    if !reader.texts.is_empty()
        && let Some(last) = reader.tokens.last_mut()
    {
        last.bad = true;
    }
    reader.tokens
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$')
}

fn is_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    /// Emits the bytes from `start`, which stands on `line`, to the current place.
    fn push(&mut self, kind: Tok, start: usize, line: u32, good: bool) {
        self.pos = self.pos.min(self.src.len());
        self.tokens.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            bad: !good,
        });
    }

    fn token(&mut self) {
        let (start, line) = (self.pos, self.line);
        match self.at(0) {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
            }
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
            b'/' if self.at(1) == b'/' => self.line_comment(),
            b'#' if start == 0 && self.at(1) == b'!' => self.line_comment(),
            b'/' if self.at(1) == b'*' => {
                let good = self.block_comment();
                self.push(Tok::BlockComment, start, line, good);
            }
            quote @ (b'\'' | b'"') => {
                let triple = self.opens_triple(quote);
                self.text(start, line, quote, triple);
            }
            b'r' if matches!(self.at(1), b'\'' | b'"') => {
                self.pos += 1;
                let good = self.raw_text();
                self.push(Tok::RawStr, start, line, good);
            }
            byte if is_start(byte) => {
                while is_part(self.at(0)) {
                    self.pos += 1;
                }
                self.push(Tok::Word, start, line, true);
            }
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            b'}' if self.texts.last().is_some_and(|text| text.braces == 0) => {
                self.pos += 1;
                if let Some(text) = self.texts.pop() {
                    self.text(start, line, text.quote, text.triple);
                }
            }
            _ => self.sign(),
        }
    }

    fn sign(&mut self) {
        let start = self.pos;
        let byte = self.at(0);
        if let Some(text) = self.texts.last_mut() {
            match byte {
                b'{' => text.braces += 1,
                b'}' => text.braces -= 1,
                _ => {}
            }
        }
        let long = b".?=<>&|+-/".contains(&self.at(1)).then(|| {
            SIGNS
                .iter()
                .find(|sign| self.src[start..].starts_with(sign))
        });
        let long = long.flatten();
        self.pos += long.map_or(1, |sign| sign.len());
        let good = long.is_some() || b"(){}[];,.:?=<>!+-*/%&|^~@#".contains(&byte);
        self.push(Tok::Punct, start, self.line, good);
    }

    fn line_comment(&mut self) {
        let start = self.pos;
        let rest = &self.src[start..];
        self.pos += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
        self.push(Tok::LineComment, start, self.line, true);
    }

    /// `/* .. /* .. */ .. */`: comments nest. Returns whether it closes.
    fn block_comment(&mut self) -> bool {
        self.pos += 2;
        let mut depth = 1u32;
        while self.pos < self.src.len() {
            match (self.at(0), self.at(1)) {
                (b'/', b'*') => {
                    depth += 1;
                    self.pos += 2;
                }
                (b'*', b'/') => {
                    depth -= 1;
                    self.pos += 2;
                    if depth == 0 {
                        return true;
                    }
                }
                (byte, _) => {
                    self.line += u32::from(byte == b'\n');
                    self.pos += 1;
                }
            }
        }
        false
    }

    /// Steps over the opening quotes and tells whether there are three.
    fn opens_triple(&mut self, quote: u8) -> bool {
        let triple = self.at(1) == quote && self.at(2) == quote;
        self.pos += if triple { 3 } else { 1 };
        triple
    }

    /// Steps over the quotes that close a text, or over one quote inside of it.
    fn closes(&mut self, quote: u8, triple: bool) -> bool {
        let closed = !triple || self.at(1) == quote && self.at(2) == quote;
        self.pos += if triple && closed { 3 } else { 1 };
        closed
    }

    /// `r'..'`, from its first quote on. Returns whether it closes.
    fn raw_text(&mut self) -> bool {
        let quote = self.at(0);
        let triple = self.opens_triple(quote);
        while self.pos < self.src.len() {
            match self.at(0) {
                byte if byte == quote => {
                    if self.closes(quote, triple) {
                        return true;
                    }
                }
                b'\n' | b'\r' if !triple => return false,
                byte => {
                    self.line += u32::from(byte == b'\n');
                    self.pos += 1;
                }
            }
        }
        false
    }

    /// The rest of a text up to its closing quote or the next `${`.
    fn text(&mut self, start: usize, line: u32, quote: u8, triple: bool) {
        let mut good = false;
        while self.pos < self.src.len() {
            match self.at(0) {
                byte if byte == quote => {
                    if self.closes(quote, triple) {
                        good = true;
                        break;
                    }
                }
                b'$' if self.at(1) == b'{' => {
                    self.pos += 2;
                    self.texts.push(Text {
                        quote,
                        triple,
                        braces: 0,
                    });
                    good = true;
                    break;
                }
                b'$' => {
                    if !(self.at(1).is_ascii_alphabetic() || self.at(1) == b'_') {
                        break;
                    }
                    self.pos += 2;
                }
                b'\\' => {
                    if !self.escape(triple) {
                        break;
                    }
                }
                b'\n' | b'\r' if !triple => break,
                byte => {
                    self.line += u32::from(byte == b'\n');
                    self.pos += 1;
                }
            }
        }
        self.push(Tok::Str, start, line, good);
    }

    /// `\n`, `\x41`, `\u0041`, `\u{1F600}`; a line can only continue in a text of three quotes.
    fn escape(&mut self, triple: bool) -> bool {
        let hex = |from: usize, to: usize| {
            self.src.get(from..to).is_some_and(|digits| {
                !digits.is_empty() && digits.iter().all(u8::is_ascii_hexdigit)
            })
        };
        let from = self.pos + 2;
        let length = match self.at(1) {
            b'x' if hex(from, from + 2) => 4,
            b'u' if self.at(2) == b'{' => {
                let rest = self.src.get(from + 1..).unwrap_or_default();
                match rest.iter().position(|&byte| byte == b'}') {
                    Some(end) if hex(from + 1, from + 1 + end) => end + 4,
                    _ => return false,
                }
            }
            b'u' if hex(from, from + 4) => 6,
            b'x' | b'u' => return false,
            b'\n' | b'\r' if !triple => return false,
            byte => {
                self.line += u32::from(byte == b'\n');
                2
            }
        };
        self.pos += length;
        true
    }

    /// Digits with `_` between them.
    fn digits(&mut self, digit: fn(&u8) -> bool) -> bool {
        let start = self.pos;
        while digit(&self.at(0)) || self.at(0) == b'_' {
            self.pos += 1;
        }
        self.pos > start && self.src[start] != b'_' && self.src[self.pos - 1] != b'_'
    }

    /// `1_000`, `0xFF`, `.5`, `2.5e-3`; `1.isEven` is a number in front of a name.
    fn number(&mut self) {
        let (start, line) = (self.pos, self.line);
        let mut good = true;
        if self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X') {
            self.pos += 2;
            good = self.digits(u8::is_ascii_hexdigit);
        } else {
            if self.at(0) != b'.' {
                good = self.digits(u8::is_ascii_digit);
            }
            if self.at(0) == b'.' && self.at(1).is_ascii_digit() {
                self.pos += 1;
                good &= self.digits(u8::is_ascii_digit);
            }
            if matches!(self.at(0), b'e' | b'E') {
                self.pos += if matches!(self.at(1), b'+' | b'-') {
                    2
                } else {
                    1
                };
                good &= self.digits(u8::is_ascii_digit);
            }
        }
        good &= !is_part(self.at(0));
        self.push(Tok::Number, start, line, good);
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

    #[test]
    fn signs_and_numbers_are_cut_like_the_language_does() {
        for (source, expected) in [
            ("a?.b ?? c", vec!["a", "?.", "b", "??", "c"]),
            ("a?..b()", vec!["a", "?..", "b", "(", ")"]),
            (
                "[...?a, ...b]",
                vec!["[", "...?", "a", ",", "...", "b", "]"],
            ),
            ("<A<B>>[]", vec!["<", "A", "<", "B", ">", ">", "[", "]"]),
            ("a >>= 1", vec!["a", ">", ">", "=", "1"]),
            ("x ~/= .5", vec!["x", "~/=", ".5"]),
            ("1..abs()", vec!["1", "..", "abs", "(", ")"]),
            ("1.5e-3.x", vec!["1.5e-3", ".", "x"]),
            ("0xFF_0 1_000", vec!["0xFF_0", "1_000"]),
            ("#a.b @c", vec!["#", "a", ".", "b", "@", "c"]),
            (
                "a/* b /* c */ */d//e",
                vec!["a", "/* b /* c */ */", "d", "//e"],
            ),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn texts_are_cut_at_their_expressions() {
        for (source, expected) in [
            ("'a $b \\' c'", vec!["'a $b \\' c'"]),
            ("'${a}${b}'", vec!["'${", "a", "}${", "b", "}'"]),
            (
                "'x${ {1: \"y${z}\"} }w'",
                vec!["'x${", "{", "1", ":", "\"y${", "z", "}\"", "}", "}w'"],
            ),
            ("r'\\${a}' b", vec!["r'\\${a}'", "b"]),
            ("'''a'b\n''' c", vec!["'''a'b\n'''", "c"]),
            ("r\"\"\"\"a\n\"\"\"", vec!["r\"\"\"\"a\n\"\"\""]),
            ("'' ''", vec!["''", "''"]),
        ] {
            let found = tokens(source.as_bytes());
            assert!(found.iter().all(|token| !token.bad), "{source}");
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn lines_count_through_comments_and_texts() {
        let lines: Vec<u32> = tokens(b"a\n/*\n*/ b '''\n${c\n}\n''' d")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 2, 3, 3, 4, 5, 6]);
    }

    /// Cut code ends, and what is not closed or no Dart is marked.
    #[test]
    fn cut_code_ends() {
        let source = "x = 'a${b('''\n${c}''')}' /* d /* */ */ + r'e' + 0x1F + 1.5e3 + '\\u{1F}';";
        for end in 0..=source.len() {
            tokens(&source.as_bytes()[..end]);
        }
        for bad in [
            "'a", "'a\n'", "'a${b", "'$'", "'\\x4'", "'\\u{}'", "r'a", "/* a", "1_", "0x", "1a",
            "1e", "a ` b", "a \\ b", "\u{e4}",
        ] {
            assert!(
                tokens(bad.as_bytes()).last().is_some_and(|token| token.bad),
                "{bad}"
            );
        }
    }
}
