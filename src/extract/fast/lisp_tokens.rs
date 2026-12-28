//! Tokens of Common Lisp. The kinds of `Tok` stand for: `Word` a symbol with or without package,
//! `Number` any other atom (numbers, `#\a`, `#*101`, `#1#`, `|a b|`), `Str` a text, `Rune` a keyword
//! or `#:name`, `Punct` a bracket or a mark in front of a form, `Regex` a mark that says nothing
//! about the form behind it (`#.`, `#1=`).

use super::lexer::{Tok, Token};

struct Reader<'a> {
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    line: u32,
    tokens: Vec<Token>,
}

/// The tokens of `text` with its comments. An unfinished text, comment or symbol and a mark that
/// the standard does not know are `bad` tokens, behind which nothing follows.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut reader = Reader {
        src: text.as_bytes(),
        text,
        pos: if text.starts_with('\u{feff}') { 3 } else { 0 },
        line: 1,
        tokens: Vec::with_capacity(text.len() / 4),
    };
    if text.starts_with("#!") {
        reader.line_comment();
    }
    while reader.pos < reader.src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        reader.token();
    }
    reader.tokens
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

/// Ends a symbol.
fn ends(byte: u8) -> bool {
    is_blank(byte) || matches!(byte, b'(' | b')' | b'"' | b';' | b'\'' | b'`' | b',')
}

/// `12`, `-1/2`, `5.`, `.5`, `1.0e-5`, `1d0`; `1+` and `-` are symbols.
pub fn is_number(text: &str) -> bool {
    let body = text.strip_prefix(['+', '-']).unwrap_or(text);
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if let Some((top, bottom)) = body.split_once('/') {
        return digits(top) && digits(bottom);
    }
    let mark = |ch: char| matches!(ch.to_ascii_lowercase(), 'e' | 's' | 'f' | 'd' | 'l');
    let (mantissa, power) = match body.split_once(mark) {
        Some((mantissa, power)) => (mantissa, power.strip_prefix(['+', '-']).unwrap_or(power)),
        None => (body, "0"),
    };
    let written = match mantissa.split_once('.') {
        Some((front, back)) => {
            (front.is_empty() || digits(front))
                && (back.is_empty() || digits(back))
                && mantissa.len() > 1
        }
        None => digits(mantissa),
    };
    written && digits(power)
}

/// The grammar knows the directives of `format` in this text: `~a`, `~:[`, `~2,'0d`. It rejects
/// the others, also where the text is none for `format`.
fn knows_directives(text: &str) -> bool {
    let bytes = text.as_bytes();
    let byte = |at: usize| bytes.get(at).copied().unwrap_or(0);
    let mut at = 1;
    while at + 1 < bytes.len() {
        match byte(at) {
            b'\\' => {
                at += 2;
                continue;
            }
            b'~' => at += 1,
            _ => {
                at += 1;
                continue;
            }
        }
        // The last `~` of a text is no directive.
        if at + 1 == bytes.len() {
            return true;
        }
        at += usize::from(matches!(byte(at), b'v' | b'V' | b'#'));
        let from = at;
        while byte(at).is_ascii_digit() || matches!(byte(at), b',' | b'\'') {
            at += 1 + usize::from(byte(at) == b'\'');
        }
        let given = bytes.get(from..at).unwrap_or_default();
        let signs = at;
        while at < signs + 2 && matches!(byte(at), b':' | b'@') {
            at += 1;
        }
        let doubled = at == signs + 2 && byte(signs) == byte(signs + 1);
        let sign = byte(at);
        let known = if given.is_empty() || at > signs {
            b"aAsSdDbBoOxXfFeEgG$rRcCpPwW%&~|{}[]()<>;^tT?iI_\n\r".contains(&sign)
        } else {
            b"sSdDbBoOxXfFeEgG$rRtT".contains(&sign)
                || b"%&~|*".contains(&sign) && !given.contains(&b',')
        };
        if doubled || !known {
            return false;
        }
        at += 1;
    }
    true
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

    fn mark(&mut self, length: usize) {
        let start = self.pos;
        self.pos += length;
        self.push(Tok::Punct, start, self.line, false);
    }

    fn line_comment(&mut self) {
        let start = self.pos;
        let rest = &self.src[start..];
        self.pos += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
        self.push(Tok::LineComment, start, self.line, false);
    }

    fn token(&mut self) {
        let (start, line) = (self.pos, self.line);
        match self.at(0) {
            b'\n' => {
                self.pos += 1;
                self.line += 1;
            }
            byte if is_blank(byte) => self.pos += 1,
            b';' => self.line_comment(),
            b'(' | b')' | b'\'' | b'`' => self.mark(1),
            b',' if self.at(1) == b'@' => self.mark(2),
            b',' if self.at(1) == b'.' => {
                super::beyond_grammar();
                self.mark(2);
            }
            b',' => self.mark(1),
            b'"' => {
                let closed = self.quoted();
                if closed && !knows_directives(&self.text[start..self.pos]) {
                    super::beyond_grammar();
                }
                self.push(Tok::Str, start, line, !closed);
            }
            b'#' => self.sharp(),
            _ => self.symbol(),
        }
    }

    /// Behind a quote up to its counterpart, which a backslash hides.
    fn quoted(&mut self) -> bool {
        self.pos += 1;
        loop {
            let rest = &self.src[self.pos.min(self.src.len())..];
            let Some(at) = memchr::memchr3(b'"', b'\\', b'\n', rest) else {
                self.pos = self.src.len();
                return false;
            };
            self.pos += at + 1;
            match rest[at] {
                b'"' => return true,
                b'\n' => self.line += 1,
                _ => self.escaped(),
            }
        }
    }

    /// The character behind a backslash.
    fn escaped(&mut self) {
        self.line += u32::from(self.at(0) == b'\n');
        let rest = self.text.get(self.pos..).unwrap_or_default();
        self.pos += rest.chars().next().map_or(0, char::len_utf8);
    }

    /// `car`, `cl:car`, `:key`, `|a b|`, `1+`, `12`
    fn symbol(&mut self) {
        let (start, line) = (self.pos, self.line);
        let mut bad = false;
        // Pieces between bars, and what the grammar does not know in a symbol.
        let (mut bars, mut spaced, mut foreign) = (0, false, false);
        while self.pos < self.src.len() && !ends(self.at(0)) {
            match self.at(0) {
                b'\\' => {
                    foreign = true;
                    self.pos += 1;
                    bad |= self.pos >= self.src.len();
                    self.escaped();
                }
                b'|' => {
                    bars += 1;
                    let inside = self.pos + 1;
                    let rest = &self.src[inside..];
                    let end = memchr::memchr(b'|', rest).unwrap_or(rest.len());
                    let piece = &rest[..end];
                    bad |= end == rest.len();
                    foreign |= piece.contains(&b'\\');
                    spaced |= piece.iter().any(|&byte| {
                        ends(byte) || matches!(byte, b':' | b'[' | b']' | b'{' | b'}' | b'^')
                    });
                    self.line += memchr::memchr_iter(b'\n', piece).count() as u32;
                    self.pos = inside + end + 1;
                }
                byte => {
                    foreign |= matches!(byte, b'[' | b']' | b'{' | b'}' | b'^');
                    self.pos += 1;
                }
            }
        }
        self.pos = self.pos.min(self.src.len());
        let whole = &self.text[start..self.pos];
        // `|a b|` alone is known, as a part of a symbol it is not.
        let alone = bars == 1 && whole.starts_with('|') && whole.ends_with('|');
        // It takes `'` into a symbol, and none that starts with `#`.
        let after = whole.trim_start_matches(':');
        let (package, name) = after.split_once(':').unwrap_or(("", after));
        let split = name.trim_start_matches(':').starts_with('#')
            || package == "."
            || package.starts_with('#')
            || whole.starts_with("+#")
            || whole.starts_with("-#")
            || is_number(package);
        if foreign || spaced && !alone || split || self.at(0) == b'\'' {
            super::beyond_grammar();
        }
        let plain = !spaced && bars == 0;
        let kind = if spaced && alone || plain && is_number(whole) {
            Tok::Number
        } else if whole.starts_with(':') {
            Tok::Rune
        } else {
            Tok::Word
        };
        let colons = whole.bytes().filter(|&byte| byte == b':').count();
        let doubled = whole.contains("::");
        bad |= plain && (colons > 1 + usize::from(doubled) || whole.ends_with(':') || whole == ".");
        if whole == "." {
            // The point of `(a . b)`.
            return self.push(Tok::Regex, start, line, false);
        }
        self.push(kind, start, line, bad);
    }

    /// `#'f`, `#(1 2)`, `#\a`, `#+sbcl`, `#|text|#` and the other marks of the standard.
    fn sharp(&mut self) {
        let (start, line) = (self.pos, self.line);
        let mut digits = 1;
        while self.at(digits).is_ascii_digit() {
            digits += 1;
        }
        let numbered = digits > 1;
        match self.at(digits) {
            b'|' if !numbered => {
                let closed = self.block_comment();
                self.push(Tok::BlockComment, start, line, !closed);
            }
            b'\'' | b'+' | b'-' if !numbered => self.mark(2),
            b'(' => self.mark(digits),
            b'.' if !numbered => {
                self.pos += 2;
                self.push(Tok::Regex, start, line, false);
            }
            b'\\' if !numbered => self.character(),
            b':' if !numbered => {
                self.pos += 1;
                // Without the mark, as the grammar has it.
                self.symbol();
            }
            b'=' if numbered => {
                super::beyond_grammar();
                self.pos += digits + 1;
                self.push(Tok::Regex, start, line, false);
            }
            b'#' if numbered => {
                self.pos += digits + 1;
                self.push(Tok::Number, start, line, false);
            }
            b'*' => self.atom(),
            b'b' | b'B' | b'o' | b'O' | b'x' | b'X' if !numbered => self.atom(),
            b'r' | b'R' if numbered => self.atom(),
            b'p' | b'P' if !numbered && self.at(2) == b'"' => self.mark(2),
            b's' | b'S' | b'c' | b'C' if !numbered && self.at(2) == b'(' => self.mark(2),
            b'a' | b'A' if numbered || self.at(2) == b'(' => self.mark(digits + 1),
            _ => {
                self.pos += 1;
                self.push(Tok::Punct, start, line, true);
            }
        }
    }

    /// `#x1F`, `#*101`
    fn atom(&mut self) {
        let start = self.pos;
        while self.pos < self.src.len() && !ends(self.at(0)) {
            self.pos += 1;
        }
        let whole = &self.text[start + 1..self.pos];
        let (radix, digits) = match whole.as_bytes().first() {
            Some(b'*') => (2, &whole[1..]),
            Some(b'b' | b'B') => (2, &whole[1..]),
            Some(b'o' | b'O') => (8, &whole[1..]),
            Some(b'x' | b'X') => (16, &whole[1..]),
            _ => {
                let (radix, digits) = whole.split_once(['r', 'R']).unwrap_or((whole, ""));
                (radix.parse().unwrap_or(0), digits)
            }
        };
        let body = digits.strip_prefix(['+', '-']).unwrap_or(digits);
        let known = (2..=36).contains(&radix)
            && (!body.is_empty() || whole.starts_with('*'))
            && body.chars().all(|ch| ch.is_digit(radix) || ch == '/');
        // The grammar knows no fraction with a radix and takes `'` into a name.
        if body.contains('/') || self.at(0) == b'\'' {
            super::beyond_grammar();
        }
        self.push(Tok::Number, start, self.line, !known);
    }

    /// `#\a`, `#\Space`, `#\(`
    fn character(&mut self) {
        let (start, line) = (self.pos, self.line);
        self.pos += 2;
        let first = self.at(0);
        let bad = self.pos >= self.src.len();
        self.escaped();
        while self.pos < self.src.len() && !ends(self.at(0)) {
            self.pos += 1;
        }
        // The grammar goes on up to a blank or a bracket.
        let bracket = matches!(first, b'(' | b')');
        let next = self.at(0);
        let ends_there =
            self.pos >= self.src.len() || is_blank(next) || matches!(next, b'(' | b')');
        if is_blank(first)
            || if bracket {
                self.pos > start + 3
            } else {
                !ends_there
            }
        {
            super::beyond_grammar();
        }
        self.push(Tok::Number, start, line, bad);
    }

    /// `#| a #| b |# c |#`
    fn block_comment(&mut self) -> bool {
        let start = self.pos;
        let mut depth = 0usize;
        while self.pos < self.src.len() {
            match (self.at(0), self.at(1)) {
                (b'#', b'|') => {
                    depth += 1;
                    self.pos += 2;
                }
                (b'|', b'#') => {
                    depth -= 1;
                    self.pos += 2;
                    if depth == 0 {
                        // The grammar takes bars in pairs and knows no comment in a comment.
                        if grammar_end(self.src, start) != self.pos {
                            super::beyond_grammar();
                        }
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
}

/// Where the grammar ends the comment that starts here.
fn grammar_end(src: &[u8], start: usize) -> usize {
    let mut at = start + 2;
    while at < src.len() {
        match (src[at], src.get(at + 1)) {
            (b'|', Some(b'#')) => return at + 2,
            (b'|', _) => at += 2,
            _ => at += 1,
        }
    }
    at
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
    fn marks_and_symbols() {
        for (source, expected) in [
            ("(a 'b)", vec!["(", "a", "'", "b", ")"]),
            ("`(,a ,@b)", vec!["`", "(", ",", "a", ",@", "b", ")"]),
            ("#'f #+a b", vec!["#'", "f", "#+", "a", "b"]),
            (
                "#(1) #2A((1))",
                vec!["#", "(", "1", ")", "#2A", "(", "(", "1", ")", ")"],
            ),
            ("#\\( #\\a) #\\;x", vec!["#\\(", "#\\a", ")", "#\\;x"]),
            ("a|b c|\\ d e", vec!["a|b c|\\ d", "e"]),
            ("cl:car a::b :k #:s", vec!["cl:car", "a::b", ":k", ":s"]),
            ("a;b\nc", vec!["a", ";b", "c"]),
            ("#|a #|b|# c|#d", vec!["#|a #|b|# c|#", "d"]),
            ("#1=(a . #1#)", vec!["#1=", "(", "a", ".", "#1#", ")"]),
            ("\"a\\\"b\"c", vec!["\"a\\\"b\"", "c"]),
            ("#p\"x\" #S(a)", vec!["#p", "\"x\"", "#S", "(", "a", ")"]),
            ("#x1F #*10", vec!["#x1F", "#*10"]),
            ("größe", vec!["größe"]),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn numbers_are_no_symbols() {
        for number in [
            "0", "-12", "+5", "5.", ".5", "1/2", "1.0e-5", "1d0", "-.5f0",
        ] {
            assert!(is_number(number), "{number}");
        }
        for symbol in [
            "1+", "-", "+", ".", "...", "1e", "e5", "1/", "a", "1.2.3", "/",
        ] {
            assert!(!is_number(symbol), "{symbol}");
        }
    }

    #[test]
    fn broken_tokens_are_marked() {
        for broken in [
            "\"a",
            "#|a",
            "#|a #|b|#",
            "|a",
            "a\\",
            "#<a>",
            "#{",
            "a:b:c",
            "a:",
            "#x",
            "#b2",
            "#or",
            "#a b",
        ] {
            assert!(is_bad(broken), "{broken}");
        }
    }

    #[test]
    fn lines_go_on_behind_long_tokens() {
        let lines: Vec<u32> = tokens("\"\n\\\n\" a #|\n|# b |\n| c")
            .iter()
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 3, 3, 4, 4, 5]);
    }

    /// Cut code ends.
    #[test]
    fn cut_code_ends() {
        let source = "#| é #|é|# |# (a|é| \\é \"\\é~5d\" #\\é #x1é #:é ,@é #1=é)";
        for (end, _) in source.char_indices() {
            tokens(&source[..end]);
        }
    }
}
