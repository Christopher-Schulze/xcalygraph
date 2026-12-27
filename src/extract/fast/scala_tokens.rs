//! Tokens of Scala. A text with an interpolator is cut at its `${..}`: a part ends with `${`, the
//! tokens of the expression follow, and the next part starts with `}`. An XML literal is cut the
//! same way at its `{..}`; its parts are `JsxText`. `$name` stays inside its part. A character
//! and a symbol (`'name`) are a `Rune`; the quote of `'{..}` and `'[..]` stands alone. A run of
//! operator characters is one token, as in the language, so `=`, `=>`, `:` and `@` are only
//! themselves when they stand alone.

use super::lexer::{Tok, Token};

/// What is open around the expression that is being read.
enum Around {
    Text {
        triple: bool,
    },
    Xml {
        /// Where the names of the open elements stand, outermost first.
        names: Vec<(usize, usize)>,
        /// Between `<name` and `>`.
        tag: bool,
    },
}

struct Frame {
    around: Around,
    /// Open braces in the expression.
    braces: u32,
}

struct Reader<'a> {
    text: &'a str,
    src: &'a [u8],
    pos: usize,
    line: u32,
    frames: Vec<Frame>,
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
        frames: Vec::new(),
        tokens: Vec::with_capacity(text.len() / 5),
    };
    while reader.pos < text.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    if !reader.frames.is_empty()
        && let Some(last) = reader.tokens.last_mut()
    {
        last.bad = true;
    }
    reader.tokens
}

fn is_letter(ch: char) -> bool {
    ch.is_ascii_alphabetic() || matches!(ch, '_' | '$') || !ch.is_ascii() && ch.is_alphabetic()
}

fn is_part(ch: char) -> bool {
    is_letter(ch) || ch.is_ascii_digit() || !ch.is_ascii() && ch.is_alphanumeric()
}

/// Mathematical and other symbols beyond ASCII, which are operator characters.
fn is_symbol(ch: char) -> bool {
    matches!(ch,
        '\u{a6}' | '\u{a9}' | '\u{ac}' | '\u{ae}' | '\u{b0}' | '\u{b1}' | '\u{d7}' | '\u{f7}'
        | '\u{3f6}' | '\u{2044}' | '\u{2052}' | '\u{207a}'..='\u{207c}' | '\u{208a}'..='\u{208c}'
        | '\u{2100}'..='\u{214f}' | '\u{2190}'..='\u{2307}' | '\u{230c}'..='\u{2328}'
        | '\u{232b}'..='\u{2426}' | '\u{249c}'..='\u{24e9}' | '\u{2500}'..='\u{2767}'
        | '\u{2794}'..='\u{27c4}' | '\u{27c7}'..='\u{27e5}' | '\u{27f0}'..='\u{2982}'
        | '\u{2999}'..='\u{29d7}' | '\u{29dc}'..='\u{29fb}' | '\u{29fe}'..='\u{2bff}'
        | '\u{1f000}'..='\u{1faff}')
}

fn is_operator(ch: char) -> bool {
    matches!(
        ch,
        '!' | '#'
            | '%'
            | '&'
            | '*'
            | '+'
            | '-'
            | '/'
            | ':'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '\\'
            | '^'
            | '|'
            | '~'
    ) || !ch.is_ascii() && is_symbol(ch)
}

/// Words behind which a value starts, so a `<` there opens an element.
fn leads_value(word: &str) -> bool {
    matches!(
        word,
        "case"
            | "catch"
            | "do"
            | "else"
            | "finally"
            | "if"
            | "return"
            | "then"
            | "throw"
            | "try"
            | "while"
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

    fn starts(&self, text: &str) -> bool {
        self.src
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(text.as_bytes()))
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
            b' ' | b'\t' | b'\r' | 0x0c | 0x1a => self.pos += 1,
            b'#' if start == 0 && self.at(1) == b'!' => self.script_head(),
            b'/' if self.at(1) == b'/' => {
                let rest = &self.src[start..];
                self.pos += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
                self.push(Tok::LineComment, start, line, true);
            }
            b'/' if self.at(1) == b'*' => {
                let good = self.block_comment();
                self.push(Tok::BlockComment, start, line, good);
            }
            b'"' => {
                let interpolated = self
                    .tokens
                    .last()
                    .is_some_and(|last| last.kind == Tok::Word && last.end as usize == start)
                    && !leads_value(self.last_text());
                let triple = self.starts("\"\"\"");
                self.pos += if triple { 3 } else { 1 };
                if interpolated {
                    self.interpolated(start, line, triple);
                } else {
                    let good = self.plain(triple);
                    self.push(Tok::Str, start, line, good);
                }
            }
            b'\'' => self.quoted(),
            b'`' => {
                let rest = &self.src[start + 1..];
                let end = memchr::memchr2(b'`', b'\n', rest).unwrap_or(rest.len());
                let good = end > 0 && rest.get(end) == Some(&b'`');
                self.pos += end + 2;
                self.push(Tok::Word, start, line, good);
            }
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            b'<' if self.starts_xml() => self.xml(start, line, Vec::new(), false),
            b'}' if self.frames.last().is_some_and(|frame| frame.braces == 0) => {
                self.pos += 1;
                match self.frames.pop().map(|frame| frame.around) {
                    Some(Around::Text { triple }) => self.interpolated(start, line, triple),
                    Some(Around::Xml { names, tag }) => self.xml(start, line, names, tag),
                    None => {}
                }
            }
            byte @ (b'(' | b')' | b'[' | b']' | b'{' | b'}' | b',' | b';' | b'.') => {
                if let Some(frame) = self.frames.last_mut() {
                    match byte {
                        b'{' => frame.braces += 1,
                        b'}' => frame.braces -= 1,
                        _ => {}
                    }
                }
                self.pos += 1;
                self.push(Tok::Punct, start, line, true);
            }
            _ => match self.here() {
                Some(ch) if is_letter(ch) => self.word(),
                Some(ch) if is_operator(ch) => {
                    self.operator();
                    self.push(Tok::Punct, start, line, true);
                }
                _ => {
                    self.step();
                    self.push(Tok::Punct, start, line, false);
                }
            },
        }
    }

    fn last_text(&self) -> &str {
        self.tokens.last().map_or("", |last| {
            self.text
                .get(last.start as usize..last.end as usize)
                .unwrap_or_default()
        })
    }

    /// `#!/bin/sh` up to its line end, or up to `!#` when a line starts so.
    fn script_head(&mut self) {
        let end = memchr::memmem::rfind(self.src, b"\n!#")
            .map(|at| at + 3)
            .or_else(|| memchr::memchr(b'\n', self.src))
            .unwrap_or(self.src.len());
        self.line += memchr::memchr_iter(b'\n', &self.src[..end]).count() as u32;
        self.pos = end;
        self.push(Tok::LineComment, 0, 1, true);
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

    /// A name or keyword. Behind a last `_` a name can end in operator characters: `size_=`.
    fn word(&mut self) {
        let (start, line) = (self.pos, self.line);
        while self.here().is_some_and(is_part) {
            self.step();
        }
        if self.pos > start + 1 && self.src[self.pos - 1] == b'_' {
            self.operator();
        }
        self.push(Tok::Word, start, line, true);
    }

    /// Operator characters up to the next comment or other character.
    fn operator(&mut self) {
        while self.here().is_some_and(is_operator)
            && !(self.at(0) == b'/' && matches!(self.at(1), b'/' | b'*'))
        {
            self.step();
        }
    }

    /// The rest of a text without an interpolator. Returns whether it closes.
    fn plain(&mut self, triple: bool) -> bool {
        while self.pos < self.src.len() {
            match self.at(0) {
                b'"' => {
                    if self.closes(triple) {
                        return true;
                    }
                }
                b'\\' if !triple => {
                    self.pos += 1;
                    if matches!(self.at(0), b'\n' | b'\r') {
                        return false;
                    }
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

    /// Steps over the quotes here. A text of three quotes ends with the last three of a run.
    fn closes(&mut self, triple: bool) -> bool {
        if !triple {
            self.pos += 1;
            return true;
        }
        let from = self.pos;
        while self.at(0) == b'"' {
            self.pos += 1;
        }
        self.pos - from >= 3
    }

    /// A part of a text with an interpolator up to its closing quote or the next `${`.
    fn interpolated(&mut self, start: usize, line: u32, triple: bool) {
        let mut good = false;
        while self.pos < self.src.len() {
            match self.at(0) {
                b'"' => {
                    if self.closes(triple) {
                        good = true;
                        break;
                    }
                }
                b'$' => {
                    self.pos += 1;
                    match self.here() {
                        Some('{') => {
                            self.pos += 1;
                            self.frames.push(Frame {
                                around: Around::Text { triple },
                                braces: 0,
                            });
                            good = true;
                            break;
                        }
                        Some('$') => self.pos += 1,
                        Some('"') => {
                            // `$"` is a quote since Scala 2.13.
                            super::beyond_grammar();
                            self.pos += 1;
                        }
                        Some(ch) if is_letter(ch) => {
                            while self.here().is_some_and(|ch| ch != '$' && is_part(ch)) {
                                self.step();
                            }
                        }
                        _ => break,
                    }
                }
                // `\${row}` still holds a value.
                b'\\' if !triple => {
                    self.pos += 1;
                    self.pos += usize::from(matches!(self.at(0), b'"' | b'\\'));
                }
                b'\n' if !triple => break,
                byte => {
                    self.line += u32::from(byte == b'\n');
                    self.pos += 1;
                }
            }
        }
        self.push(Tok::Str, start, line, good);
    }

    /// `'a'`, `'\n'`, `'\u0041'`, `'name`, or the quote of `'{..}` and `'[..]`.
    fn quoted(&mut self) {
        let (start, line) = (self.pos, self.line);
        self.pos += 1;
        if self.at(0) == b'\\' {
            self.pos += 1;
            if self.at(0) == b'u' {
                while self.at(0) == b'u' {
                    self.pos += 1;
                }
                while self.at(0).is_ascii_hexdigit() {
                    self.pos += 1;
                }
            } else if self.at(0).is_ascii_digit() {
                while self.at(0).is_ascii_digit() {
                    self.pos += 1;
                }
            } else {
                self.step();
            }
            let good = self.at(0) == b'\'';
            self.pos += 1;
            self.push(Tok::Rune, start, line, good);
            return;
        }
        let Some(ch) = self.here().filter(|&ch| ch != '\n' && ch != '\r') else {
            self.push(Tok::Rune, start, line, false);
            return;
        };
        if self.at(ch.len_utf8()) == b'\'' {
            self.pos += ch.len_utf8() + 1;
            self.push(Tok::Rune, start, line, true);
        } else if is_letter(ch) {
            while self.here().is_some_and(is_part) {
                self.step();
            }
            self.push(Tok::Rune, start, line, true);
        } else if is_operator(ch) {
            let from = self.pos;
            self.operator();
            // A comment behind the quote is no name.
            self.push(Tok::Rune, start, line, self.pos > from);
        } else {
            self.push(Tok::Punct, start, line, matches!(ch, '{' | '['));
        }
    }

    /// Digits with `_` between them.
    fn digits(&mut self, digit: fn(&u8) -> bool) -> bool {
        let start = self.pos;
        while digit(&self.at(0)) || self.at(0) == b'_' {
            self.pos += 1;
        }
        self.pos > start && self.src[start] != b'_' && self.src[self.pos - 1] != b'_'
    }

    /// `1_000L`, `0xFF`, `.5`, `2.5e-3f`; `1.max` is a number in front of a name.
    fn number(&mut self) {
        let (start, line) = (self.pos, self.line);
        let mut good = true;
        if self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X' | b'b' | b'B') {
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
            if matches!(self.at(0), b'f' | b'F' | b'd' | b'D') {
                self.pos += 1;
            }
        }
        if matches!(self.at(0), b'l' | b'L') {
            self.pos += 1;
        }
        good &= !self.here().is_some_and(is_part);
        self.push(Tok::Number, start, line, good);
    }

    /// An element, comment or other node of XML starts at this `<`, where no operator can stand.
    fn starts_xml(&self) -> bool {
        let rest = self.text.get(self.pos + 1..).unwrap_or_default();
        let opens = rest.starts_with("!--")
            || rest.starts_with("![CDATA[")
            || rest.starts_with(|ch: char| ch != '$' && is_letter(ch))
            || rest.starts_with('?') && rest[1..].starts_with(|ch: char| ch.is_ascii_alphabetic());
        if !opens {
            return false;
        }
        let last = self
            .tokens
            .iter()
            .rev()
            .find(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment));
        let Some(last) = last else { return true };
        let text = self
            .text
            .get(last.start as usize..last.end as usize)
            .unwrap_or_default();
        let between = &self.src[last.end as usize..self.pos];
        let operand = match last.kind {
            Tok::Word => !leads_value(text),
            // `if (small) <a/>`, but `rows(1)<b`
            Tok::Punct => matches!(text, ")" | "]" | "}") && between.is_empty(),
            Tok::JsxText => false,
            Tok::Str => !text.ends_with("${"),
            _ => true,
        };
        !operand || between.contains(&b'\n')
    }

    /// Steps over a name of XML and tells where it stands.
    fn xml_name(&mut self) -> Option<(usize, usize)> {
        let start = self.pos;
        while self.here().is_some_and(|ch| {
            ch != '$'
                && (is_letter(ch)
                    || self.pos > start && (is_part(ch) || matches!(ch, '-' | '.' | ':')))
        }) {
            self.step();
        }
        (self.pos > start).then_some((start, self.pos))
    }

    fn xml_space(&mut self) {
        while self.at(0).is_ascii_whitespace() {
            self.step();
        }
    }

    /// Steps behind the next `end`.
    fn skip_to(&mut self, end: &str) -> bool {
        let rest = &self.src[self.pos..];
        let found = memchr::memmem::find(rest, end.as_bytes());
        let length = found.map_or(rest.len(), |at| at + end.len());
        self.line += memchr::memchr_iter(b'\n', &rest[..length]).count() as u32;
        self.pos += length;
        found.is_some()
    }

    /// A part of an XML literal up to its end or the next `{`.
    fn xml(&mut self, start: usize, line: u32, mut names: Vec<(usize, usize)>, mut tag: bool) {
        let good = loop {
            if self.pos >= self.src.len() {
                break false;
            }
            if tag {
                self.xml_space();
                if self.starts("/>") {
                    self.pos += 2;
                    names.pop();
                    tag = false;
                } else if self.at(0) == b'>' {
                    self.pos += 1;
                    tag = false;
                    continue;
                } else {
                    if self.xml_name().is_none() {
                        break false;
                    }
                    self.xml_space();
                    if self.at(0) != b'=' {
                        break false;
                    }
                    self.pos += 1;
                    self.xml_space();
                    match self.at(0) {
                        b'{' => {
                            self.open_xml(names, tag);
                            break true;
                        }
                        quote @ (b'"' | b'\'') => {
                            self.pos += 1;
                            let from = self.pos;
                            let end = if quote == b'"' { "\"" } else { "'" };
                            if !self.skip_to(end) || self.src[from..self.pos].contains(&b'<') {
                                break false;
                            }
                        }
                        _ => break false,
                    }
                    continue;
                }
            } else if self.starts("</") {
                self.pos += 2;
                let src = self.src;
                let closed = self.xml_name().map(|(from, to)| &src[from..to]);
                let opened = names.pop().map(|(from, to)| &src[from..to]);
                self.xml_space();
                if closed.is_none() || closed != opened || self.at(0) != b'>' {
                    break false;
                }
                self.pos += 1;
            } else if self.at(0) == b'<' {
                let end = if self.starts("<!--") {
                    "-->"
                } else if self.starts("<![CDATA[") {
                    "]]>"
                } else if self.starts("<?") {
                    "?>"
                } else {
                    self.pos += 1;
                    let Some(name) = self.xml_name() else {
                        break false;
                    };
                    names.push(name);
                    tag = true;
                    continue;
                };
                self.pos += if end == "-->" { 4 } else { 2 };
                if !self.skip_to(end) {
                    break false;
                }
            } else {
                match (self.at(0), self.at(1)) {
                    (b'{', b'{') | (b'}', b'}') => self.pos += 2,
                    (b'{', _) => {
                        self.open_xml(names, tag);
                        break true;
                    }
                    (b'}', _) => break false,
                    _ => self.step(),
                }
                continue;
            }
            if names.is_empty() {
                break true;
            }
        };
        self.push(Tok::JsxText, start, line, good);
    }

    fn open_xml(&mut self, names: Vec<(usize, usize)>, tag: bool) {
        self.pos += 1;
        self.frames.push(Frame {
            around: Around::Xml { names, tag },
            braces: 0,
        });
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
    fn names_signs_and_numbers_are_cut_like_the_language_does() {
        for (source, expected) in [
            ("a_=(b)", vec!["a_=", "(", "b", ")"]),
            ("x: _*", vec!["x", ":", "_", "*"]),
            ("f(_+_)", vec!["f", "(", "_", "+", "_", ")"]),
            ("a_: B", vec!["a_:", "B"]),
            ("a::b /: c", vec!["a", "::", "b", "/:", "c"]),
            ("a+/*b*/c", vec!["a", "+", "/*b*/", "c"]),
            ("x=>y ⇒ z", vec!["x", "=>", "y", "⇒", "z"]),
            ("1.max(2.5e-3f)", vec!["1", ".", "max", "(", "2.5e-3f", ")"]),
            ("0xFFL .5 1_000L", vec!["0xFFL", ".5", "1_000L"]),
            ("`a b`.c", vec!["`a b`", ".", "c"]),
            (
                "'a' 'b '\\'' '\\u0041'",
                vec!["'a'", "'b", "'\\''", "'\\u0041'"],
            ),
            ("'{ x } '[T]", vec!["'", "{", "x", "}", "'", "[", "T", "]"]),
            ("/* a /* b */ */ c//d", vec!["/* a /* b */ */", "c", "//d"]),
            ("größe", vec!["größe"]),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn texts_are_cut_at_their_expressions() {
        for (source, expected) in [
            ("\"a ${b}\"", vec!["\"a ${b}\""]),
            ("s\"$a ${b}c\"", vec!["s", "\"$a ${", "b", "}c\""]),
            (
                "s\"${ {f\"${x}\"} }\"",
                vec!["s", "\"${", "{", "f", "\"${", "x", "}\"", "}", "}\""],
            ),
            ("s\"$$a\\\"\" b", vec!["s", "\"$$a\\\"\"", "b"]),
            ("\"\"\"a\"b\n\"\"\"\" c", vec!["\"\"\"a\"b\n\"\"\"\"", "c"]),
            (
                "raw\"\"\"\\${a}\"\"\"",
                vec!["raw", "\"\"\"\\${", "a", "}\"\"\""],
            ),
            ("case\"a\"", vec!["case", "\"a\""]),
            ("\"\" \"\"", vec!["\"\"", "\"\""]),
        ] {
            let found = tokens(source);
            assert!(found.iter().all(|token| !token.bad), "{source}");
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn xml_is_cut_at_its_expressions() {
        for (source, expected) in [
            (
                "a = <b c=\"1\" d={e}>{{f}} {g}<h/></b>",
                vec![
                    "a",
                    "=",
                    "<b c=\"1\" d={",
                    "e",
                    "}>{{f}} {",
                    "g",
                    "}<h/></b>",
                ],
            ),
            ("(<a/><b/>)", vec!["(", "<a/>", "<b/>", ")"]),
            (
                "<!-- { --> <![CDATA[<{]]>",
                vec!["<!-- { -->", "<![CDATA[<{]]>"],
            ),
            ("a <b", vec!["a", "<", "b"]),
            ("return <b/>", vec!["return", "<b/>"]),
        ] {
            let found = tokens(source);
            assert!(found.iter().all(|token| !token.bad), "{source}");
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn a_script_head_is_one_comment() {
        assert_eq!(
            texts("#!/bin/sh\nexec scala \"$0\"\n!#\na"),
            ["#!/bin/sh\nexec scala \"$0\"\n!#", "a"]
        );
        let lines: Vec<u32> = tokens("#!/bin/scala\n/*\n*/ a s\"\"\"\n${b\n}\n\"\"\" c")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 2, 3, 3, 3, 4, 5, 6]);
    }

    /// Cut code ends, and what is not closed or no Scala is marked.
    #[test]
    fn cut_code_ends() {
        let source =
            "x = s\"a${b(\"\"\"\n\"\"\")}\\\"ä\" /* d /* */ */ + '\\n' + 0x1F + <a b={c}>é{d}</a>;";
        for (end, _) in source.char_indices() {
            tokens(&source[..end]);
        }
        for bad in [
            "\"a",
            "\"a\n\"",
            "s\"a${b",
            "s\"$ \"",
            "s\"$1\"",
            "'",
            "''",
            "`a",
            "``",
            "/* a",
            "1_",
            "0x",
            "1a",
            "<a>",
            "<a></b>",
            "<a b>c</a>",
            "<a>}</a>",
            "a \u{201c}",
        ] {
            assert!(tokens(bad).last().is_some_and(|token| token.bad), "{bad}");
        }
    }
}
