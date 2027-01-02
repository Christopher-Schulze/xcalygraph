//! Tokens of Elixir. Texts are cut at their `#{..}`, whose code is read as tokens, too; every
//! opening token knows its partner. A line break in front of an operator that goes on with the
//! expression, or behind a comma or dot, is none.

use crate::extract::operators::Operators;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `row`, `valid?`, `...` and any word behind a dot.
    Name,
    /// `Shop.Row`
    Alias,
    /// A reserved word.
    Word,
    /// An operator that stands for its function: `+` of `&+/2` and `Kernel.+`.
    Named,
    /// `name: `
    Key,
    Number,
    Char,
    Atom,
    /// An operator, `,`, `.` or `%`.
    Sign,
    /// `(`, `[`, `{` or `<<`.
    Open,
    Close,
    /// The opening quote of a string, plain or `"""`.
    Text,
    /// The same of a charlist, a sigil or a quoted atom.
    Quoted,
    /// `#{` inside of a text.
    Insert,
    InsertEnd,
    /// The closing quote with the modifiers behind it.
    End,
    /// The closing quote and the colon of `"name": `.
    KeyEnd,
    Line,
    Semicolon,
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Kind,
    pub start: u32,
    pub end: u32,
    /// The other bracket or quote of a pair, else the token itself.
    pub partner: u32,
}

pub struct Tokens {
    pub list: Vec<Token>,
    pub comments: Vec<Range<usize>>,
}

/// A text that is being read; code of an insert can stand in between.
struct Open {
    token: usize,
    close: u8,
    /// `"""` and `'''` close in a line of their own.
    lines: bool,
    inserts: bool,
    sigil: bool,
}

struct Reader<'a> {
    text: &'a str,
    src: &'a [u8],
    pos: usize,
    list: Vec<Token>,
    comments: Vec<Range<usize>>,
    /// Open brackets and inserts.
    brackets: Vec<usize>,
    texts: Vec<Open>,
}

/// Operators, longest first. `~` alone opens a sigil.
static SIGNS: Operators = Operators::new(&[
    "===", "!==", "|||", "&&&", "<<<", ">>>", "<<~", "~>>", "<~>", "<|>", "~~~", "^^^", "+++",
    "---", "==", "!=", "=~", "<=", ">=", "&&", "||", "<>", "++", "--", "..", "//", "**", "::",
    "=>", "->", "<-", "\\\\", "|>", "<~", "~>", "<<", ">>", "+", "-", "*", "/", "<", ">", "=", "|",
    "&", "^", "!", "@", ".", ",", "%", "(", "[", "{",
]);

/// Names that are no operator, but keys and atoms.
const SPECIAL: [&str; 5] = ["<<>>", "..//", "%{}", "{}", "..."];

/// The tokens of `text`, or the byte where they stop to be Elixir.
pub fn tokens(text: &str) -> Result<Tokens, usize> {
    let mut reader = Reader {
        text,
        src: text.as_bytes(),
        pos: 0,
        list: Vec::with_capacity(text.len() / 4),
        comments: Vec::new(),
        brackets: Vec::new(),
        texts: Vec::new(),
    };
    while reader.pos < reader.src.len() {
        if reader.token().is_err() {
            return Err(reader.pos.min(text.len()));
        }
    }
    if let Some(&open) = reader.brackets.last() {
        return Err(reader.list[open].start as usize);
    }
    Ok(Tokens {
        list: reader.list,
        comments: reader.comments,
    })
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn is_part(ch: char) -> bool {
    ch.is_alphanumeric()
        || ch == '_'
        || matches!(
            ch,
            '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{94d}' | '\u{200c}' | '\u{200d}'
        )
}

fn starts_name(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic() && !ch.is_uppercase()
}

/// Words that name nothing.
fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "true"
            | "false"
            | "nil"
            | "do"
            | "end"
            | "fn"
            | "after"
            | "else"
            | "rescue"
            | "catch"
            | "and"
            | "or"
            | "not"
            | "in"
            | "when"
    )
}

/// The expression above goes on with this operator.
fn goes_on(sign: &str) -> bool {
    !matches!(
        sign,
        "+" | "-" | "&" | "^" | "!" | "@" | "," | "%" | "~~~" | "(" | "[" | "{" | "<<" | ">>"
    )
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    fn ahead(&self, text: &str) -> bool {
        self.src
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(text.as_bytes()))
    }

    fn char_at(&self, at: usize) -> Option<char> {
        self.text.get(at..).and_then(|rest| rest.chars().next())
    }

    fn push(&mut self, kind: Kind, start: usize) {
        let partner = self.list.len() as u32;
        self.list.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            partner,
        });
    }

    fn last_is(&self, sign: &str) -> bool {
        self.list.last().is_some_and(|token| {
            token.kind == Kind::Sign
                && self.src[token.start as usize..token.end as usize] == *sign.as_bytes()
        })
    }

    /// A colon and a blank stand `offset` bytes ahead.
    fn is_key(&self, offset: usize) -> bool {
        self.at(offset) == b':' && is_space(self.at(offset + 1))
    }

    /// The first byte that is no blank, `offset` bytes ahead or later.
    fn beyond_blanks(&self, offset: usize) -> usize {
        let mut at = offset;
        while is_blank(self.at(at)) {
            at += 1;
        }
        at
    }

    fn token(&mut self) -> Result<(), ()> {
        let start = self.pos;
        match self.at(0) {
            b' ' | b'\t' => self.pos += 1,
            b'\r' if self.at(1) == b'\n' => self.pos += 1,
            b'\\' if self.at(1) == b'\n' => self.pos += 2,
            b'\\' if self.at(1) == b'\r' && self.at(2) == b'\n' => self.pos += 3,
            b'\n' => {
                self.pos += 1;
                let open = self
                    .list
                    .last()
                    .is_none_or(|token| matches!(token.kind, Kind::Line | Kind::Semicolon))
                    || self.last_is(",")
                    || self.last_is(".");
                if !open {
                    self.push(Kind::Line, start);
                }
            }
            b';' => {
                self.pos += 1;
                match self.list.last().map(|token| token.kind) {
                    Some(Kind::Semicolon) => {
                        self.pos = start;
                        return Err(());
                    }
                    Some(Kind::Line) => self.list.truncate(self.list.len() - 1),
                    _ => {}
                }
                self.push(Kind::Semicolon, start);
            }
            b'#' => {
                while self.pos < self.src.len() && self.at(0) != b'\n' {
                    self.pos += 1;
                }
                let end = if self.src[self.pos - 1] == b'\r' {
                    self.pos - 1
                } else {
                    self.pos
                };
                self.comments.push(start..end);
            }
            b'"' | b'\'' => {
                let kind = if self.at(0) == b'"' {
                    Kind::Text
                } else {
                    Kind::Quoted
                };
                return self.open_text(kind, start, true, false);
            }
            b'0'..=b'9' => return self.number(start),
            b'?' => return self.character(start),
            b':' if self.at(1) != b':' || self.at(2) == b':' => return self.atom(start),
            b'A'..=b'Z' => return self.alias(start),
            b')' | b']' | b'}' => return self.close(start, 1),
            b'>' if self.at(1) == b'>' && self.at(2) != b'>' => return self.close(start, 2),
            b'~' if self.at(1).is_ascii_alphabetic() => return self.sigil(start),
            byte if byte == b'_' || !byte.is_ascii_punctuation() => return self.word(start),
            _ => return self.sign(start),
        }
        Ok(())
    }

    fn close(&mut self, start: usize, length: usize) -> Result<(), ()> {
        let open = self.brackets.last().copied().ok_or(())?;
        let token = self.list[open];
        let pair = match self.src[token.start as usize] {
            b'(' => b')',
            b'[' => b']',
            b'<' => b'>',
            _ => b'}',
        };
        (pair == self.at(0)).then_some(()).ok_or(())?;
        self.brackets.truncate(self.brackets.len() - 1);
        self.pos += length;
        let here = self.list.len();
        self.list[open].partner = here as u32;
        let insert = token.kind == Kind::Insert;
        self.push(if insert { Kind::InsertEnd } else { Kind::Close }, start);
        self.list[here].partner = open as u32;
        if insert { self.content() } else { Ok(()) }
    }

    /// `~r/a/i`, `~H"""`, `~SQL(..)`
    fn sigil(&mut self, start: usize) -> Result<(), ()> {
        let inserts = self.at(1).is_ascii_lowercase();
        self.pos += 2;
        if !inserts {
            while self.at(0).is_ascii_uppercase() || self.at(0).is_ascii_digit() {
                self.pos += 1;
            }
        }
        self.open_text(Kind::Quoted, start, inserts, true)
    }

    /// The opening quote at this place, then its text.
    fn open_text(
        &mut self,
        kind: Kind,
        start: usize,
        inserts: bool,
        sigil: bool,
    ) -> Result<(), ()> {
        let quote = self.at(0);
        let close = match quote {
            b'(' if sigil => b')',
            b'[' if sigil => b']',
            b'{' if sigil => b'}',
            b'<' if sigil => b'>',
            b'/' | b'|' if sigil => quote,
            b'"' | b'\'' => quote,
            _ => return Err(()),
        };
        let atom = self.src[start] == b':';
        let lines =
            matches!(quote, b'"' | b'\'') && self.at(1) == quote && self.at(2) == quote && !atom;
        self.pos += if lines { 3 } else { 1 };
        let token = self.list.len();
        self.push(kind, start);
        if lines {
            // Nothing else stands in the first line.
            let rest = self.beyond_blanks(0);
            let ends =
                self.at(rest) == b'\n' || self.at(rest) == b'\r' && self.at(rest + 1) == b'\n';
            ends.then_some(()).ok_or(())?;
        }
        self.texts.push(Open {
            token,
            close,
            lines,
            inserts,
            sigil,
        });
        self.content()
    }

    /// The text up to its end or the next insert.
    fn content(&mut self) -> Result<(), ()> {
        let (close, lines, inserts, sigil) = match self.texts.last() {
            Some(open) => (open.close, open.lines, open.inserts, open.sigil),
            None => return Err(()),
        };
        while self.pos < self.src.len() {
            let byte = self.at(0);
            if byte == b'\\' {
                self.escape(close, lines, inserts, sigil)?;
            } else if byte == b'#' && inserts && self.at(1) == b'{' {
                let start = self.pos;
                self.pos += 2;
                self.brackets.push(self.list.len());
                self.push(Kind::Insert, start);
                return Ok(());
            } else if byte == b'\n' && lines {
                while is_space(self.at(0)) {
                    self.pos += 1;
                }
                if self.at(0) == close && self.at(1) == close && self.at(2) == close {
                    return self.end_text(3);
                }
            } else if byte == close && !lines {
                return self.end_text(1);
            } else {
                self.pos += 1;
            }
        }
        Err(())
    }

    /// `\n`, `\x41`, `\u{1F600}`; a sigil can hold any.
    fn escape(&mut self, close: u8, lines: bool, inserts: bool, sigil: bool) -> Result<(), ()> {
        let next = self.at(1);
        if lines && (next == b'\n' || next == b'\r') {
            // The line break can stand in front of the closing quotes.
            self.pos += 1;
            return Ok(());
        }
        if inserts && matches!(next, b'x' | b'u') {
            let digits = |from: usize| {
                let mut count = 0;
                while self.at(from + count).is_ascii_hexdigit() {
                    count += 1;
                }
                count
            };
            let wanted = if next == b'x' { 2 } else { 4 };
            let valid = if self.at(2) == b'{' {
                let count = digits(3);
                count > 0 && self.at(3 + count) == b'}'
            } else {
                digits(2) >= wanted
            };
            if !valid && !sigil {
                return Err(());
            }
            if !valid && !(next == b'x' && digits(2) == 1) {
                super::beyond_grammar();
            }
        }
        if !inserts && next == b'\\' && self.at(2) == close && !lines {
            // `~S(\\)`: the grammar takes the bracket for an escaped one.
            super::beyond_grammar();
        }
        self.pos += 1;
        let length = self.char_at(self.pos).ok_or(())?.len_utf8();
        self.pos += length;
        Ok(())
    }

    fn end_text(&mut self, length: usize) -> Result<(), ()> {
        let start = self.pos;
        self.pos += length;
        let open = self.texts.pop().ok_or(())?;
        let mut kind = Kind::End;
        let quote = self.src[self.list[open.token].start as usize];
        if open.sigil {
            while self.at(0).is_ascii_alphanumeric() {
                self.pos += 1;
            }
        } else if !open.lines && quote != b':' && self.is_key(0) {
            self.pos += 1;
            kind = Kind::KeyEnd;
        } else if self.at(0) == b':' && self.at(1) != b':' {
            return Err(());
        }
        let here = self.list.len();
        self.list[open.token].partner = here as u32;
        self.push(kind, start);
        self.list[here].partner = open.token as u32;
        Ok(())
    }

    /// `1_000`, `0xff`, `2.5e-3`
    fn number(&mut self, start: usize) -> Result<(), ()> {
        let based: Option<fn(u8) -> bool> = match (self.at(0), self.at(1)) {
            (b'0', b'x') => Some(|byte| byte.is_ascii_hexdigit()),
            (b'0', b'o') => Some(|byte| matches!(byte, b'0'..=b'7')),
            (b'0', b'b') => Some(|byte| matches!(byte, b'0' | b'1')),
            _ => None,
        };
        if let Some(is_digit) = based {
            self.pos += 2;
            self.digits(is_digit)?;
        } else {
            let decimal: fn(u8) -> bool = |byte| byte.is_ascii_digit();
            self.digits(decimal)?;
            if self.at(0) == b'.' && self.at(1).is_ascii_digit() {
                self.pos += 1;
                self.digits(decimal)?;
                if matches!(self.at(0), b'e' | b'E') {
                    self.pos += 1;
                    self.pos += usize::from(matches!(self.at(0), b'+' | b'-'));
                    self.digits(decimal)?;
                }
            }
        }
        let ends = self.char_at(self.pos).is_none_or(|ch| !is_part(ch));
        ends.then_some(()).ok_or(())?;
        self.push(Kind::Number, start);
        Ok(())
    }

    /// Digits with single `_` between them.
    fn digits(&mut self, is_digit: fn(u8) -> bool) -> Result<(), ()> {
        is_digit(self.at(0)).then_some(()).ok_or(())?;
        while is_digit(self.at(0)) || self.at(0) == b'_' && is_digit(self.at(1)) {
            self.pos += 1;
        }
        Ok(())
    }

    /// `?a`, `?\n`, `?"`
    fn character(&mut self, start: usize) -> Result<(), ()> {
        self.pos += 1;
        if self.at(0) == b'\\' {
            self.pos += 1;
        }
        let ch = self.char_at(self.pos).ok_or(())?;
        (ch != '\n' && ch != '\r').then_some(()).ok_or(())?;
        self.pos += ch.len_utf8();
        self.push(Kind::Char, start);
        Ok(())
    }

    /// `:row`, `:valid?`, `:+`, `:"any text"`
    fn atom(&mut self, start: usize) -> Result<(), ()> {
        self.pos += 1;
        if matches!(self.at(0), b'"' | b'\'') {
            return self.open_text(Kind::Quoted, start, true, false);
        }
        let first = self.char_at(self.pos).ok_or(())?;
        if first == '_' || first.is_alphabetic() {
            self.name(true);
        } else {
            let sign = SPECIAL
                .iter()
                .find(|sign| self.ahead(sign))
                .copied()
                .or_else(|| SIGNS.first(self.src.get(self.pos..)?))
                .ok_or(())?;
            if matches!(sign, "(" | "[" | "{" | "," | "<<" | ">>") {
                return Err(());
            }
            self.pos += sign.len();
        }
        self.push(Kind::Atom, start);
        Ok(())
    }

    /// Moves behind a name with its mark; `@` belongs to atoms.
    fn name(&mut self, atom: bool) {
        while let Some(ch) = self.char_at(self.pos) {
            if !is_part(ch) && !(atom && ch == '@') {
                break;
            }
            self.pos += ch.len_utf8();
        }
        if matches!(self.at(0), b'?' | b'!') {
            self.pos += 1;
        }
    }

    /// The colon that makes the word read a key; a key can hold `@` like an atom.
    fn key(&mut self, start: usize) -> bool {
        let end = self.pos;
        if self.at(0) == b'@' {
            self.name(true);
        }
        if self.is_key(0) {
            self.pos += 1;
            self.push(Kind::Key, start);
            return true;
        }
        self.pos = end;
        false
    }

    /// `Shop.Row`, over line breaks, too.
    fn alias(&mut self, start: usize) -> Result<(), ()> {
        let segment = |reader: &mut Self| {
            while reader.at(0).is_ascii_alphanumeric() || reader.at(0) == b'_' {
                reader.pos += 1;
            }
        };
        segment(self);
        if self.key(start) {
            return Ok(());
        }
        loop {
            let mut at = 0;
            while is_space(self.at(at)) {
                at += 1;
            }
            if self.at(at) != b'.' {
                break;
            }
            at += 1;
            while is_space(self.at(at)) {
                at += 1;
            }
            if !self.at(at).is_ascii_uppercase() {
                break;
            }
            self.pos += at;
            segment(self);
        }
        let next = self.char_at(self.pos).unwrap_or(' ');
        let ends = !(is_part(next) || matches!(next, '?' | '!') && self.at(1) != b'=')
            && (next != ':' || self.at(1) == b':');
        ends.then_some(()).ok_or(())?;
        self.join_lines(false);
        self.push(Kind::Alias, start);
        Ok(())
    }

    /// A token that goes on with the expression above takes the line break back.
    fn join_lines(&mut self, goes_on: bool) {
        if goes_on
            && self
                .list
                .last()
                .is_some_and(|token| token.kind == Kind::Line)
        {
            self.list.truncate(self.list.len() - 1);
        }
    }

    fn word(&mut self, start: usize) -> Result<(), ()> {
        let first = self.char_at(start).ok_or(())?;
        starts_name(first).then_some(()).ok_or(())?;
        self.name(false);
        if self.key(start) {
            return Ok(());
        }
        if self.at(0) == b':' && self.at(1) != b':' {
            return Err(());
        }
        let word = &self.text[start..self.pos];
        if word == "notin" {
            // The grammar reads `not in`.
            super::beyond_grammar();
        }
        if self.last_is(".") || !is_reserved(word) {
            self.push(Kind::Name, start);
            return Ok(());
        }
        let operator = matches!(word, "and" | "or" | "not" | "in" | "when");
        let blanks = self.beyond_blanks(0);
        if operator && self.at(blanks) == b'/' {
            self.push(Kind::Named, start);
            return Ok(());
        }
        if word == "not"
            && self.at(blanks) == b'i'
            && self.at(blanks + 1) == b'n'
            && self
                .char_at(self.pos + blanks + 2)
                .is_none_or(|ch| !is_part(ch) && !matches!(ch, ':' | '!' | '?'))
        {
            self.pos += blanks + 2;
            self.join_lines(true);
            self.push(Kind::Sign, start);
            return Ok(());
        }
        self.join_lines(word == "do" || operator && word != "not");
        let kind = if operator && word != "not" {
            Kind::Sign
        } else {
            Kind::Word
        };
        self.push(kind, start);
        Ok(())
    }

    fn sign(&mut self, start: usize) -> Result<(), ()> {
        if let Some(special) = SPECIAL.iter().find(|special| self.ahead(special)) {
            let length = special.len();
            let named = *special == "..//" && self.at(length) == b'/';
            if self.is_key(length) || *special == "..." || named {
                let kind = if self.is_key(length) {
                    self.pos += 1;
                    Kind::Key
                } else if named {
                    // `&..///3`
                    super::beyond_grammar();
                    Kind::Named
                } else {
                    Kind::Name
                };
                self.pos += length;
                self.push(kind, start);
                return Ok(());
            }
        }
        let sign = SIGNS.first(self.src.get(self.pos..).ok_or(())?).ok_or(())?;
        // `&//2` names the division.
        let captured = sign == "//" && self.last_is("&") && self.at(2) != b'/';
        let sign = if captured { "/" } else { sign };
        self.pos += sign.len();
        if matches!(sign, "(" | "[" | "{" | "<<") {
            self.brackets.push(self.list.len());
            self.push(Kind::Open, start);
            return Ok(());
        }
        if self.is_key(0) && !matches!(sign, "," | "::") {
            self.pos += 1;
            self.push(Kind::Key, start);
            return Ok(());
        }
        let plain = matches!(sign, "." | "," | "%") || sign == "&" && self.ahead("//");
        let blanks = self.beyond_blanks(0);
        if !plain && (self.last_is(".") || self.at(blanks) == b'/') {
            self.push(Kind::Named, start);
            return Ok(());
        }
        if sign == "%" {
            let next = self.char_at(self.pos).ok_or(())?;
            (!next.is_whitespace()).then_some(()).ok_or(())?;
        }
        self.join_lines(goes_on(sign));
        self.push(Kind::Sign, start);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, tokens};

    #[test]
    fn texts_names_and_lines_are_told_apart() {
        use Kind::{
            Alias, Atom, Char, Close, End, Insert, InsertEnd, Key, KeyEnd, Line, Name, Named,
            Number, Open, Quoted, Sign, Text, Word,
        };
        for (source, expected) in [
            ("a\n|> b\n+ c", vec![Name, Sign, Name, Line, Sign, Name]),
            (
                "\"a#{b[\"c\"]}\\\"\"",
                vec![Text, Insert, Name, Open, Text, End, Close, InsertEnd, End],
            ),
            ("[\"a b\": 1, c: ?\"]", {
                vec![Open, Text, KeyEnd, Number, Sign, Key, Char, Close]
            }),
            ("&+/2", vec![Sign, Named, Sign, Number]),
            ("&//2", vec![Sign, Named, Sign, Number]),
            ("Shop\n.Row.end", vec![Alias, Sign, Name]),
            ("~S(\\)) ~r/#{a}/i", {
                vec![Quoted, End, Quoted, Insert, Name, InsertEnd, End]
            }),
            ("~H\"\"\"\n <a/>\n \"\"\"", vec![Quoted, End]),
            ("x not in y", vec![Name, Sign, Name]),
            ("if a\ndo b end", { vec![Name, Name, Word, Name, Word] }),
            (":a@b :+ :\"c d\"", vec![Atom, Atom, Quoted, End]),
        ] {
            let found: Vec<Kind> = tokens(source).map_or_else(
                |_| Vec::new(),
                |found| found.list.iter().map(|token| token.kind).collect(),
            );
            assert_eq!(found, expected, "{source}");
        }
        for invalid in [
            "\"a",
            "'a\n",
            "(a]",
            "a)",
            "1_",
            "1a",
            "0b2",
            "a;;b",
            "\"\"\"a\"\"\"",
            "~ab(c)",
            "\"\\xg\"",
            "% {}",
            "a:b",
            "Row?",
            "{",
        ] {
            assert!(tokens(invalid).is_err(), "{invalid}");
        }
    }
}
