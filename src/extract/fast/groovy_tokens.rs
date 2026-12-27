//! Tokens of Groovy. A text with `${..}` in it is cut there: the first part ends with `${`, the
//! tokens of the expression follow, and the next part starts with `}`. `$name.part` stays inside
//! its part. Texts are `'..'`, `'''..'''` (`RawStr`), `".."`, `"""..."""`, `/../` and `$/../$`
//! (`Str`). Signs are one token each (`?.`, `<=>`), but `>` always stands alone, since
//! `Map<A, List<B>>` closes two lists; the parser puts `>>` and `>=` together.

use super::lexer::{Tok, Token};

/// Signs of more than one byte, longest first.
const SIGNS: [&[u8]; 38] = [
    b"<..<", b"==~", b"===", b"!==", b"<=>", b"**=", b"<<=", b"..<", b"<..", b"...", b"??.", b"=~",
    b"==", b"!=", b"<=", b"<<", b"**", b"*.", b"*=", b"..", b".&", b".@", b"?.", b"?:", b"?=",
    b"::", b"->", b"++", b"--", b"&&", b"||", b"+=", b"-=", b"/=", b"%=", b"&=", b"|=", b"^=",
];

/// How a text ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    /// `"`
    Double,
    /// `"""`
    Triple,
    /// `/`
    Slash,
    /// `/$`
    Dollar,
}

/// A text that is open.
#[derive(Clone, Copy)]
struct Text {
    quote: Quote,
    /// Open braces in the expression that is being read.
    braces: u32,
}

struct Reader<'a> {
    text: &'a str,
    src: &'a [u8],
    pos: usize,
    line: u32,
    /// Texts whose `${..}` is being read, outermost first.
    texts: Vec<Text>,
    tokens: Vec<Token>,
}

/// The tokens of `text`, comments included. What the language does not know ends the list with a
/// `bad` token.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut reader = Reader {
        text,
        src: text.as_bytes(),
        pos: 0,
        line: 1,
        texts: Vec::new(),
        tokens: Vec::with_capacity(text.len() / 5),
    };
    while reader.pos < text.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    if !reader.texts.is_empty()
        && let Some(last) = reader.tokens.last_mut()
    {
        last.bad = true;
    }
    reader.tokens
}

fn is_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || matches!(ch, '_' | '$') || !ch.is_ascii() && ch.is_alphabetic()
}

fn is_part(ch: char) -> bool {
    is_start(ch) || ch.is_ascii_digit() || !ch.is_ascii() && ch.is_alphanumeric()
}

/// Words behind which a value starts, so a `/` there opens a text.
fn leads_value(word: &str) -> bool {
    matches!(
        word,
        "as" | "assert"
            | "case"
            | "do"
            | "else"
            | "in"
            | "instanceof"
            | "return"
            | "throw"
            | "yield"
    )
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    /// The character here; every position that is asked for stands between two characters.
    fn here(&self) -> Option<char> {
        self.text.get(self.pos..)?.chars().next()
    }

    fn step(&mut self) {
        match self.here() {
            Some(ch) => {
                self.line += u32::from(ch == '\n');
                self.pos += ch.len_utf8();
            }
            None => self.pos += 1,
        }
    }

    fn starts(&self, text: &[u8]) -> bool {
        self.src
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(text))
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
            b' ' | b'\t' | b'\r' | 0x0c => self.pos += 1,
            // A line that goes on in the next one
            b'\\' if self.at(1) == b'\n' => {
                self.pos += 2;
                self.line += 1;
            }
            b'\\' if self.at(1) == b'\r' && self.at(2) == b'\n' => {
                self.pos += 3;
                self.line += 1;
            }
            b'/' if self.at(1) == b'/' => self.line_comment(),
            b'#' if start == 0 && self.at(1) == b'!' => self.line_comment(),
            b'/' if self.at(1) == b'*' => {
                let rest = self.src.get(start + 2..).unwrap_or_default();
                let end = memchr::memmem::find(rest, b"*/");
                self.pos = end.map_or(self.src.len(), |end| start + end + 4);
                self.line += memchr::memchr_iter(b'\n', &self.src[start..self.pos]).count() as u32;
                self.push(Tok::BlockComment, start, line, end.is_some());
            }
            b'\'' => {
                let triple = self.starts(b"'''");
                self.pos += if triple { 3 } else { 1 };
                let good = self.plain(triple);
                self.push(Tok::RawStr, start, line, good);
            }
            b'"' => {
                let triple = self.starts(b"\"\"\"");
                self.pos += if triple { 3 } else { 1 };
                let quote = if triple { Quote::Triple } else { Quote::Double };
                self.part(start, line, quote);
            }
            b'/' if self.starts_value() => {
                self.pos += 1;
                self.part(start, line, Quote::Slash);
                if self.tokens.last().is_some_and(|token| token.bad) {
                    // Nothing closes it: a sign.
                    self.tokens.pop();
                    (self.pos, self.line) = (start, line);
                    self.sign();
                }
            }
            b'$' if self.at(1) == b'/' && self.starts_value() => {
                self.pos += 2;
                self.part(start, line, Quote::Dollar);
            }
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            b'}' if self.texts.last().is_some_and(|text| text.braces == 0) => {
                self.pos += 1;
                if let Some(text) = self.texts.pop() {
                    self.part(start, line, text.quote);
                }
            }
            _ => match self.here() {
                Some(ch) if is_start(ch) => {
                    while self.here().is_some_and(is_part) {
                        self.step();
                    }
                    self.push(Tok::Word, start, line, true);
                }
                Some(ch) if ch.is_ascii() => self.sign(),
                _ => {
                    self.step();
                    self.push(Tok::Punct, start, line, false);
                }
            },
        }
    }

    /// No value ends in front of this place, so a `/` divides nothing.
    fn starts_value(&self) -> bool {
        let last = self
            .tokens
            .iter()
            .rev()
            .find(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment));
        let Some(last) = last else { return true };
        // A line of a table can start with `/pattern/`; a division has a blank behind its sign.
        let between = &self.src[last.end as usize..self.pos.max(last.end as usize)];
        if between.contains(&b'\n') && self.at(0) == b'/' && !self.at(1).is_ascii_whitespace() {
            return true;
        }
        let text = self
            .text
            .get(last.start as usize..last.end as usize)
            .unwrap_or_default();
        match last.kind {
            Tok::Word => leads_value(text),
            Tok::Punct => !matches!(text, ")" | "]" | "}" | "++" | "--"),
            Tok::Str => text.ends_with("${"),
            _ => false,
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
        let long = b".?=<>&|+-:*@~^".contains(&self.at(1)).then(|| {
            SIGNS
                .iter()
                .find(|sign| self.src[start..].starts_with(sign))
        });
        let long = long.flatten();
        self.pos += long.map_or(1, |sign| sign.len());
        let good = long.is_some() || b"(){}[];,.:?=<>!+-*/%&|^~@".contains(&byte);
        self.push(Tok::Punct, start, self.line, good);
    }

    fn line_comment(&mut self) {
        let start = self.pos;
        let rest = &self.src[start..];
        self.pos += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
        self.push(Tok::LineComment, start, self.line, true);
    }

    /// The rest of `'..'` or `'''..'''`. Returns whether it closes.
    fn plain(&mut self, triple: bool) -> bool {
        while self.pos < self.src.len() {
            match self.at(0) {
                b'\'' if !triple => {
                    self.pos += 1;
                    return true;
                }
                b'\'' if self.starts(b"'''") => {
                    self.pos += 3;
                    return true;
                }
                b'\\' => {
                    self.pos += 1;
                    self.step();
                }
                b'\n' if !triple => return false,
                byte => {
                    self.line += u32::from(byte == b'\n');
                    self.pos += 1;
                }
            }
        }
        false
    }

    /// The length of what closes the text here, if it does.
    fn closes(&self, quote: Quote) -> Option<usize> {
        let end: &[u8] = match quote {
            Quote::Double => b"\"",
            Quote::Triple => b"\"\"\"",
            Quote::Slash => b"/",
            Quote::Dollar => b"/$",
        };
        self.starts(end).then_some(end.len())
    }

    /// A part of a text up to what closes it or the next `${`.
    fn part(&mut self, start: usize, line: u32, quote: Quote) {
        let slashy = matches!(quote, Quote::Slash | Quote::Dollar);
        let mut good = false;
        while self.pos < self.src.len() {
            if let Some(length) = self.closes(quote) {
                self.pos += length;
                good = true;
                break;
            }
            match self.at(0) {
                b'$' if self.at(1) == b'{' => {
                    self.pos += 2;
                    self.texts.push(Text { quote, braces: 0 });
                    good = true;
                    break;
                }
                b'$' if quote == Quote::Dollar && matches!(self.at(1), b'$' | b'/') => {
                    self.pos += 2;
                }
                b'$' => {
                    self.pos += 1;
                    let names = self.here().is_some_and(|ch| ch != '$' && is_start(ch));
                    if !names && !slashy {
                        break;
                    }
                }
                b'\\' if quote == Quote::Slash => {
                    self.pos += if self.at(1) == b'/' { 2 } else { 1 };
                }
                b'\\' if !slashy => {
                    self.pos += 1;
                    self.step();
                }
                b'\n' if quote == Quote::Double => break,
                byte => {
                    self.line += u32::from(byte == b'\n');
                    self.pos += 1;
                }
            }
        }
        self.push(Tok::Str, start, line, good);
    }

    /// Digits with `_` between them.
    fn digits(&mut self, digit: fn(&u8) -> bool) -> bool {
        let start = self.pos;
        while digit(&self.at(0)) || self.at(0) == b'_' {
            self.pos += 1;
        }
        self.pos > start && self.src[start] != b'_' && self.src[self.pos - 1] != b'_'
    }

    /// `1_000L`, `0xFF`, `2.5e-3f`, `10G`; `1.times` is a number in front of a name.
    fn number(&mut self) {
        let (start, line) = (self.pos, self.line);
        let mut good = true;
        if self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X' | b'b' | b'B' | b'o' | b'O') {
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
        if b"lLgGiIfFdD".contains(&self.at(0)) {
            self.pos += 1;
        }
        good &= !self.here().is_some_and(is_part);
        self.push(Tok::Number, start, line, good);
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

    #[test]
    fn signs_and_numbers_are_cut_like_the_language_does() {
        for (source, expected) in [
            ("a?.b ?: c", vec!["a", "?.", "b", "?:", "c"]),
            ("a*.b.&c", vec!["a", "*.", "b", ".&", "c"]),
            ("0..<n", vec!["0", "..<", "n"]),
            ("1..3", vec!["1", "..", "3"]),
            ("1.5e-3f.x", vec!["1.5e-3f", ".", "x"]),
            ("<A<B>>[]", vec!["<", "A", "<", "B", ">", ">", "[", "]"]),
            ("a <=> b ==~ c", vec!["a", "<=>", "b", "==~", "c"]),
            (
                "[a: 1, *: b]",
                vec!["[", "a", ":", "1", ",", "*", ":", "b", "]"],
            ),
            ("a/* b */c//d", vec!["a", "/* b */", "c", "//d"]),
            ("a \\\n b", vec!["a", "b"]),
            ("a / b / c", vec!["a", "/", "b", "/", "c"]),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn texts_are_cut_at_their_expressions() {
        for (source, expected) in [
            ("'a ${b} \\''", vec!["'a ${b} \\''"]),
            ("\"$a.b ${c}\"", vec!["\"$a.b ${", "c", "}\""]),
            (
                "\"x${ {\"y${z}\"} }\"",
                vec!["\"x${", "{", "\"y${", "z", "}\"", "}", "}\""],
            ),
            (
                "\"\"\"a\"b\n${c}\"\"\"",
                vec!["\"\"\"a\"b\n${", "c", "}\"\"\""],
            ),
            ("a = /b\\/$c$/ ", vec!["a", "=", "/b\\/$c$/"]),
            ("(~/a${b}/)", vec!["(", "~", "/a${", "b", "}/", ")"]),
            ("a = $/b/c$$d/$", vec!["a", "=", "$/b/c$$d/$"]),
            ("'''a'b\n'''", vec!["'''a'b\n'''"]),
            ("'' \"\"", vec!["''", "\"\""]),
        ] {
            let found = tokens(source);
            assert!(found.iter().all(|token| !token.bad), "{source}");
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn lines_count_through_comments_and_texts() {
        let lines: Vec<u32> = tokens("a\n/*\n*/ b '''\n''' \"\"\"\n${c\n}\n\"\"\" d")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 2, 3, 3, 4, 5, 6, 7]);
    }

    /// Cut code ends, and what is not closed or no Groovy is marked.
    #[test]
    fn cut_code_ends() {
        let source =
            "x = \"a${b(\"\"\"\n\"\"\")}\\\"ä\" /* d */ + /é\\/${f}/ + $/g$h/$ + 0x1F + 'i\\n';";
        for (end, _) in source.char_indices() {
            tokens(&source[..end]);
        }
        for bad in [
            "'a",
            "'a\n'",
            "\"a${b",
            "\"$ \"",
            "\"$1\"",
            "\"a\n\"",
            "'''a",
            "/* a",
            "1_",
            "0x",
            "1a",
            "a ` b",
            "a # b",
            "a = $/b",
            "a \u{201c}",
        ] {
            assert!(tokens(bad).last().is_some_and(|token| token.bad), "{bad}");
        }
    }
}
