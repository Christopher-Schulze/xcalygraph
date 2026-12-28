//! Tokens of C, C++ and Objective-C.
//!
//! Operators are one token each, except that `>` always stands alone (`>>` may close two template
//! argument lists) and that C has no `::`. A preprocessor line is one `Regex` token up to its line
//! break, with the lines that a backslash or a comment joins to it. A text or character that the
//! language does not allow is a `bad` token; reading goes on behind it, since it may stand in a
//! branch that nobody compiles. In Objective-C a keyword and a text have their `@` in front:
//! `@interface`, `@"row"`; any other `@` is a sign.

use super::lexer::{Tok, Token};
use std::ops::Range;

pub struct Source {
    pub tokens: Vec<Token>,
    /// Where comments stand, those in preprocessor lines included.
    pub comments: Vec<Range<usize>>,
    /// The first literal that the language knows and its grammar does not.
    pub beyond: bool,
}

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    cpp: bool,
    objc: bool,
    /// Only blanks and comments stand in front on this line.
    fresh: bool,
    out: Source,
}

/// Operators of more than one sign, longest first. `>` is missing on purpose.
const OPERATORS: [&[u8]; 25] = [
    b"<=>", b"<<=", b"...", b"->*", b"->", b"++", b"--", b"<<", b"<=", b"==", b"!=", b"&&", b"||",
    b"+=", b"-=", b"*=", b"/=", b"%=", b"&=", b"|=", b"^=", b".*", b"::", b"##", b"<:",
];

/// Words that are keywords behind `@`.
const OBJECT_WORDS: [&[u8]; 26] = [
    b"autoreleasepool",
    b"available",
    b"catch",
    b"class",
    b"compatibility_alias",
    b"defs",
    b"dynamic",
    b"encode",
    b"end",
    b"finally",
    b"implementation",
    b"import",
    b"interface",
    b"optional",
    b"package",
    b"private",
    b"property",
    b"protected",
    b"protocol",
    b"public",
    b"required",
    b"selector",
    b"synchronized",
    b"synthesize",
    b"throw",
    b"try",
];

/// The tokens of `src` in source order.
pub fn read(src: &[u8], cpp: bool, objc: bool) -> Source {
    let mut reader = Reader {
        src,
        pos: if src.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        },
        line: 1,
        cpp,
        objc,
        fresh: true,
        out: Source {
            tokens: Vec::with_capacity(src.len() / 4),
            comments: Vec::new(),
            beyond: false,
        },
    };
    while reader.pos < src.len() {
        reader.token();
    }
    reader.out
}

pub fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

/// Length of `digits('digits)*` at the start of `text`.
fn digits(text: &[u8], digit: fn(u8) -> bool) -> usize {
    let mut end = 0;
    loop {
        let run = text[end..].iter().take_while(|&&byte| digit(byte)).count();
        if run == 0 {
            // A separator stands between digits.
            return end.saturating_sub(1);
        }
        end += run;
        if text.get(end) != Some(&b'\'') {
            return end;
        }
        end += 1;
    }
}

fn is_decimal(byte: u8) -> bool {
    byte.is_ascii_digit()
}

fn is_hexadecimal(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

fn is_binary(byte: u8) -> bool {
    matches!(byte, b'0' | b'1')
}

fn is_octal(byte: u8) -> bool {
    matches!(byte, b'0'..=b'7')
}

/// `e+10` behind a number, or 0.
fn exponent(text: &[u8], marks: [u8; 2]) -> usize {
    if !text.first().is_some_and(|byte| marks.contains(byte)) {
        return 0;
    }
    let sign = usize::from(matches!(text.get(1), Some(b'+' | b'-')));
    match digits(&text[1 + sign..], is_decimal) {
        0 => 0,
        length => 1 + sign + length,
    }
}

/// A number split into its digits and its suffix, and whether it has a fraction or an exponent.
/// `None` when the text is no number of the language.
fn split_number(text: &[u8]) -> Option<(usize, bool)> {
    let prefix = text.get(..2).unwrap_or_default().to_ascii_lowercase();
    let (start, digit): (usize, fn(u8) -> bool) = match prefix.as_slice() {
        b"0x" => (2, is_hexadecimal),
        b"0b" => (2, is_binary),
        _ => (0, is_decimal),
    };
    let whole = digits(&text[start..], digit);
    let mut end = start + whole;
    let mut fraction = 0;
    let mut real = false;
    if prefix != b"0b" && text.get(end) == Some(&b'.') {
        fraction = digits(&text[end + 1..], digit);
        end += 1 + fraction;
        real = true;
    }
    if whole == 0 && fraction == 0 {
        return None;
    }
    let power = match prefix.as_slice() {
        b"0x" => exponent(&text[end..], *b"pP"),
        b"0b" => 0,
        _ => exponent(&text[end..], *b"eE"),
    };
    // `0x1.8` needs its exponent.
    if prefix == b"0x" && real && power == 0 {
        return None;
    }
    real |= power > 0;
    let octal = start == 0 && !real && whole > 1 && text[0] == b'0';
    if octal && !text[..end].iter().all(|&b| is_octal(b) || b == b'\'') {
        return None;
    }
    Some((end + power, real))
}

/// The suffixes that the grammar of C++ takes for part of a number.
fn grammar_suffix(suffix: &[u8], real: bool) -> bool {
    if real {
        return matches!(
            suffix,
            b"" | b"f"
                | b"F"
                | b"l"
                | b"L"
                | b"bf16"
                | b"BF16"
                | b"f16"
                | b"f32"
                | b"f64"
                | b"f128"
                | b"F16"
                | b"F32"
                | b"F64"
                | b"F128"
        );
    }
    integer_suffix(suffix)
}

fn integer_suffix(suffix: &[u8]) -> bool {
    let lower = suffix.to_ascii_lowercase();
    let mixed = suffix.windows(2).any(|pair| pair == b"lL" || pair == b"Ll");
    !mixed
        && matches!(
            lower.as_slice(),
            b"" | b"u" | b"l" | b"ll" | b"z" | b"ul" | b"lu" | b"ull" | b"llu" | b"uz" | b"zu"
        )
}

/// `10.3.1`, `10_3`: a version of a system in `@available`.
pub fn is_version(text: &[u8]) -> bool {
    let parts = text.split(|byte| matches!(byte, b'.' | b'_'));
    (text.contains(&b'_') || parts.clone().count() > 2) && parts.clone().all(is_all_digits)
}

fn is_all_digits(text: &[u8]) -> bool {
    !text.is_empty() && text.iter().all(u8::is_ascii_digit)
}

/// Whether the language has the number, and whether the grammar takes it.
fn number(text: &[u8], cpp: bool, objc: bool) -> (bool, bool) {
    if objc && is_version(text) {
        // The reader takes it only where a version stands.
        return (true, true);
    }
    if text
        .iter()
        .all(|byte| byte.is_ascii_digit() || *byte == b'.')
        && memchr::memchr_iter(b'.', text).count() > 1
    {
        // `DEPRECATED(8.3.0)`: only a macro can take it.
        return (true, false);
    }
    let Some((end, real)) = split_number(text) else {
        return (false, false);
    };
    let suffix = &text[end..];
    if cpp {
        // Any other word behind it is a literal operator: `10ms`, `4_km`.
        let named = suffix.first().is_some_and(|byte| !byte.is_ascii_digit())
            && suffix.iter().all(|&byte| is_word_byte(byte));
        let known = grammar_suffix(suffix, real) || named;
        return (known, known);
    }
    let plain = suffix.iter().all(|byte| {
        matches!(
            byte.to_ascii_lowercase(),
            b'u' | b'l' | b'w' | b'f' | b'b' | b'd'
        )
    });
    let lower = suffix.to_ascii_lowercase();
    // Imaginary numbers and the extended types of GNU.
    let known = integer_suffix(suffix)
        || grammar_suffix(suffix, true)
        || matches!(
            lower.as_slice(),
            b"i" | b"j"
                | b"fi"
                | b"if"
                | b"li"
                | b"il"
                | b"q"
                | b"w"
                | b"k"
                | b"r"
                | b"hr"
                | b"lr"
                | b"uk"
                | b"ur"
                | b"hk"
                | b"lk"
                | b"wb"
                | b"uwb"
                | b"wbu"
                | b"df"
                | b"dd"
                | b"dl"
                | b"d"
                | b"f32x"
                | b"f64x"
                | b"ui"
                | b"uli"
                | b"ulli"
                | b"i8"
                | b"i16"
                | b"i32"
                | b"i64"
                | b"ui8"
                | b"ui16"
                | b"ui32"
                | b"ui64"
        );
    (known, plain)
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    fn push(&mut self, kind: Tok, start: usize, line: u32, bad: bool) {
        self.fresh = false;
        self.pos = self.pos.min(self.src.len());
        self.out.tokens.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            bad,
        });
    }

    /// Length of a backslash with the line break that it hides at `offset`, or 0.
    fn splice(&self, offset: usize) -> usize {
        match (self.at(offset), self.at(offset + 1), self.at(offset + 2)) {
            (b'\\', b'\n', _) => 2,
            (b'\\', b'\r', b'\n') => 3,
            _ => 0,
        }
    }

    /// The character here when it is not ASCII.
    fn wide(&self) -> Option<char> {
        let rest = &self.src[self.pos.min(self.src.len())..];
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
        match self.at(0) {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
                self.fresh = true;
            }
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
            b'\\' if self.splice(0) > 0 => {
                self.pos += self.splice(0);
                self.line += 1;
            }
            b'#' if self.fresh => self.directive(),
            b'/' if self.at(1) == b'/' => self.line_comment(true),
            b'/' if self.at(1) == b'*' => self.block_comment(true),
            b'"' => self.text(start),
            b'\'' => self.character(start),
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            b'\\' => self.word(),
            b'@' if self.objc => self.object_sign(),
            byte if is_word_byte(byte) => self.word(),
            0x80.. => match self.wide() {
                Some(blank) if blank.is_whitespace() || blank == '\u{feff}' => {
                    self.pos += blank.len_utf8();
                }
                Some(letter) if letter.is_alphabetic() => self.word(),
                other => {
                    self.pos += other.map_or(1, char::len_utf8);
                    self.push(Tok::Punct, start, self.line, true);
                }
            },
            _ => self.operator(),
        }
    }

    /// `@end`, `@"text"` or the sign alone.
    fn object_sign(&mut self) {
        let start = self.pos;
        self.pos += 1;
        if self.at(0) == b'"' {
            return self.text(start);
        }
        let rest = &self.src[self.pos..];
        let length = rest.iter().take_while(|&&byte| is_word_byte(byte)).count();
        if OBJECT_WORDS.contains(&&rest[..length]) {
            self.pos += length;
            return self.push(Tok::Word, start, self.line, false);
        }
        self.push(Tok::Punct, start, self.line, false);
    }

    fn operator(&mut self) {
        let start = self.pos;
        let rest = &self.src[start..];
        let found = OPERATORS
            .iter()
            .find(|operator| rest.starts_with(operator))
            .filter(|operator| match **operator {
                b"::" | b"->*" | b"<=>" | b".*" => self.cpp,
                // `<:` is a bracket, but not in `<::`.
                b"<:" => rest.get(2) != Some(&b':'),
                _ => true,
            });
        self.pos += match found {
            Some(operator) => operator.len(),
            None if rest.starts_with(b"->") => 2,
            None => 1,
        };
        let known = matches!(
            rest[0],
            b'(' | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b';'
                | b','
                | b'.'
                | b':'
                | b'?'
                | b'='
                | b'<'
                | b'>'
                | b'+'
                | b'-'
                | b'*'
                | b'/'
                | b'%'
                | b'&'
                | b'|'
                | b'^'
                | b'!'
                | b'~'
        );
        let known = known && !matches!(found, Some(&b"<:"));
        self.push(Tok::Punct, start, self.line, !known);
    }

    /// Over a line comment, up to its line break. `apart`: it is a token of its own.
    fn line_comment(&mut self, apart: bool) {
        let (start, line, fresh) = (self.pos, self.line, self.fresh);
        while self.pos < self.src.len() && self.at(0) != b'\n' {
            let splice = self.splice(0);
            self.line += u32::from(splice > 0);
            self.pos += splice.max(1);
        }
        // The grammar leaves the line break of `\r\n` with the comment, like the engine.
        self.out.comments.push(start..self.pos);
        if apart {
            self.push(Tok::LineComment, start, line, false);
            self.fresh = fresh;
        }
    }

    fn block_comment(&mut self, apart: bool) {
        let (start, line, fresh) = (self.pos, self.line, self.fresh);
        let end = memchr::memmem::find(&self.src[start + 2..], b"*/");
        self.pos = end.map_or(self.src.len(), |end| start + 2 + end + 2);
        let text = &self.src[start..self.pos];
        self.line += memchr::memchr_iter(b'\n', text).count() as u32;
        self.out.comments.push(start..self.pos);
        if apart || end.is_none() {
            self.push(Tok::BlockComment, start, line, end.is_none());
            self.fresh = fresh;
        }
    }

    /// `#if A \` with the lines that belong to it.
    fn directive(&mut self) {
        let (start, line) = (self.pos, self.line);
        while self.pos < self.src.len() && self.at(0) != b'\n' {
            let splice = self.splice(0);
            if splice > 0 {
                self.line += 1;
                self.pos += splice;
                continue;
            }
            match self.at(0) {
                b'/' if self.at(1) == b'*' => self.block_comment(false),
                b'/' if self.at(1) == b'/' => self.line_comment(false),
                quote @ (b'"' | b'\'') => {
                    // A text hides `/*`; one that stays open is an apostrophe in prose.
                    let rest = &self.src[self.pos + 1..];
                    let mut length = 0;
                    while rest
                        .get(length)
                        .is_some_and(|&byte| byte != quote && byte != b'\n')
                    {
                        length += if rest[length] == b'\\' && rest.get(length + 1) != Some(&b'\n') {
                            2
                        } else {
                            1
                        };
                    }
                    let closed = rest.get(length) == Some(&quote);
                    self.pos += if closed { length + 2 } else { 1 };
                }
                _ => self.pos += 1,
            }
        }
        // An open comment is a token of its own and takes the rest of the file.
        if self.out.tokens.last().is_some_and(|token| {
            token.bad && token.kind == Tok::BlockComment && token.end as usize == self.pos
        }) {
            return;
        }
        let end = self.src[start..self.pos].trim_ascii_end().len();
        let behind = self.pos;
        self.pos = start + end;
        self.push(Tok::Regex, start, line, false);
        self.pos = behind;
    }

    fn number(&mut self) {
        let start = self.pos;
        loop {
            let byte = self.at(0);
            if matches!(byte, b'+' | b'-') {
                let hexadecimal =
                    self.src[start..].starts_with(b"0x") || self.src[start..].starts_with(b"0X");
                let mark = self.src[self.pos - 1].to_ascii_lowercase();
                if mark != if hexadecimal { b'p' } else { b'e' } {
                    break;
                }
            } else if byte == b'\'' {
                if !self.at(1).is_ascii_alphanumeric() {
                    break;
                }
            } else if !(is_word_byte(byte) || byte == b'.') {
                break;
            }
            self.pos += 1;
        }
        let (known, plain) = number(&self.src[start..self.pos], self.cpp, self.objc);
        self.out.beyond |= known && !plain;
        self.push(Tok::Number, start, self.line, !(known || plain));
    }

    fn word(&mut self) {
        let start = self.pos;
        loop {
            let byte = self.at(0);
            if is_word_byte(byte) {
                self.pos += 1;
            } else if byte == b'\\' {
                // `\u00e9` in a name.
                let length = match self.at(1) {
                    b'u' => 6,
                    b'U' => 10,
                    _ => 0,
                };
                let digits = self.src.get(self.pos + 2..self.pos + length);
                if length == 0
                    || !digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
                {
                    break;
                }
                self.pos += length;
            } else if byte >= 0x80 {
                let Some(letter) = self.wide().filter(|letter| letter.is_alphanumeric()) else {
                    break;
                };
                self.pos += letter.len_utf8();
            } else {
                break;
            }
        }
        if self.pos == start {
            self.pos += 1;
            return self.push(Tok::Punct, start, self.line, true);
        }
        let prefix = &self.src[start..self.pos];
        match self.at(0) {
            b'"' if matches!(prefix, b"L" | b"u" | b"U" | b"u8") => self.text(start),
            b'\'' if matches!(prefix, b"L" | b"u" | b"U" | b"u8") => self.character(start),
            b'"' if matches!(prefix, b"R" | b"LR" | b"uR" | b"UR" | b"u8R") => {
                self.raw_text(start);
            }
            // A word that a line break cuts in two is no name that anyone can look up.
            b'\\' if self.splice(0) > 0 => {
                let behind = self.at(self.splice(0));
                self.push(Tok::Word, start, self.line, is_word_byte(behind));
            }
            _ => self.push(Tok::Word, start, self.line, false),
        }
    }

    /// The word right behind a literal of C++ names its operator: `"a"s`.
    fn literal_suffix(&mut self) {
        if self.cpp && (self.at(0).is_ascii_alphabetic() || self.at(0) == b'_') {
            while is_word_byte(self.at(0)) {
                self.pos += 1;
            }
        }
    }

    /// Over an escape in a text; false for one that the language does not have.
    fn escape(&mut self) -> bool {
        let splice = self.splice(0);
        if splice > 0 {
            // The grammar takes `\` with the carriage return and stops at the line break.
            self.out.beyond |= splice == 3;
            self.pos += splice;
            self.line += 1;
            return true;
        }
        let kind = self.at(1);
        self.pos += 2;
        let needed = match kind {
            b'x' => 1,
            b'u' => 4,
            b'U' => 8,
            0x80.. => {
                self.pos -= 1;
                self.pos += self.wide().map_or(1, char::len_utf8);
                return true;
            }
            _ => return true,
        };
        if self.at(0) == b'{' {
            self.out.beyond = true;
            return true;
        }
        let digits = self.src[self.pos.min(self.src.len())..]
            .iter()
            .take(needed)
            .take_while(|byte| byte.is_ascii_hexdigit())
            .count();
        self.pos += digits;
        digits == needed
    }

    /// A text whose quote stands here; `start` is its prefix.
    fn text(&mut self, start: usize) {
        let line = self.line;
        self.pos += 1;
        let mut known = true;
        loop {
            if self.pos >= self.src.len() {
                return self.push(Tok::Str, start, line, true);
            }
            match self.at(0) {
                b'"' => break,
                b'\n' => return self.push(Tok::Str, start, line, true),
                b'\\' => known &= self.escape(),
                _ => self.pos += 1,
            }
        }
        self.pos += 1;
        self.literal_suffix();
        self.push(Tok::Str, start, line, !known);
    }

    fn character(&mut self, start: usize) {
        let line = self.line;
        self.pos += 1;
        let first = self.pos;
        let mut known = true;
        loop {
            if self.pos >= self.src.len() || self.at(0) == b'\n' {
                return self.push(Tok::Rune, start, line, true);
            }
            match self.at(0) {
                b'\'' => break,
                b'\\' => known &= self.escape(),
                _ => self.pos += 1,
            }
        }
        known &= self.pos > first;
        self.pos += 1;
        self.literal_suffix();
        self.push(Tok::Rune, start, line, !known);
    }

    /// `R"x(...)x"`; C has it as an extension of GNU.
    fn raw_text(&mut self, start: usize) {
        let line = self.line;
        self.out.beyond |= !self.cpp;
        self.pos += 1;
        let rest = &self.src[self.pos..];
        let mark = rest
            .iter()
            .take(17)
            .position(|&byte| byte == b'(')
            .filter(|&length| {
                !rest[..length]
                    .iter()
                    .any(|byte| byte.is_ascii_whitespace() || matches!(byte, b')' | b'\\' | b'"'))
            });
        let Some(mark) = mark else {
            return self.push(Tok::RawStr, start, line, true);
        };
        let mut close = vec![b')'];
        close.extend_from_slice(&rest[..mark]);
        close.push(b'"');
        let end = memchr::memmem::find(&rest[mark..], &close);
        let length = end.map_or(rest.len(), |end| mark + end + close.len());
        self.line += memchr::memchr_iter(b'\n', &rest[..length]).count() as u32;
        self.pos += length;
        self.literal_suffix();
        self.push(Tok::RawStr, start, line, end.is_none());
    }
}
