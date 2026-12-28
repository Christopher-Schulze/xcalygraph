//! Tokens of Fortran in free and in fixed form. A statement ends with a token of its own, `Rune`,
//! where the grammar places the end: behind the line break or the semicolon, or in front of a
//! comment. A preprocessor line is one token, `RawStr`.

use super::lexer::{Tok, Token};
use super::tree::{Condition, Extra, Tokens};

/// How the lines of a file are laid out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Free,
    /// Statements stand in the columns 7 to 72.
    Fixed,
    /// The same without an end at column 72.
    Wide,
}

/// Signs of several bytes, longest first.
const SIGNS: [&str; 10] = ["**", "//", "==", "/=", "<=", ">=", "=>", "::", "..", "(/"];

struct Reader<'a> {
    src: &'a [u8],
    form: Form,
    pos: usize,
    /// Where the text of the line ends that is read.
    limit: usize,
    line: u32,
    tokens: Tokens,
    /// `&` stood last: the statement goes on.
    joined: bool,
    /// Only blanks stand in front of this place on its line.
    fresh: bool,
    /// Where the last line of a statement in fixed form ends.
    ends: usize,
    bad: bool,
}

/// The tokens of `src`. An unfinished text and a stray byte are `bad` tokens, behind which nothing
/// follows.
pub fn tokens(src: &[u8], form: Form) -> Tokens {
    let mut reader = Reader {
        src,
        form,
        pos: if src.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        },
        limit: src.len(),
        line: 1,
        tokens: Tokens {
            toks: Vec::with_capacity(src.len() / 4),
            extras: Vec::new(),
        },
        joined: false,
        fresh: true,
        ends: 0,
        bad: false,
    };
    if form == Form::Free {
        while reader.pos < src.len() && !reader.bad {
            reader.step();
        }
        if reader.joined && !reader.bad {
            reader.push(Tok::Punct, src.len(), true);
        }
        reader.end_statement(src.len(), src.len());
    } else {
        while reader.pos < src.len() && !reader.bad {
            reader.fixed_line();
        }
        reader.end_statement(reader.ends, reader.ends);
    }
    reader.tokens
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_part(byte: u8) -> bool {
    is_start(byte) || byte.is_ascii_digit()
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        let place = self.pos + offset;
        if place < self.limit {
            self.src[place]
        } else {
            0
        }
    }

    fn push(&mut self, kind: Tok, start: usize, bad: bool) {
        self.bad |= bad;
        self.joined = false;
        self.fresh = false;
        self.tokens.toks.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line: self.line,
            bad,
        });
    }

    /// Takes a semicolon.
    fn semicolon(&mut self) {
        self.pos += 1;
        if !self.end_statement(self.pos - 1, self.pos) {
            // The grammar takes one without a statement in front in few places.
            super::beyond_grammar();
        }
    }

    /// Ends the open statement; false when there is none.
    fn end_statement(&mut self, start: usize, end: usize) -> bool {
        let open = self
            .tokens
            .toks
            .last()
            .is_some_and(|last| !matches!(last.kind, Tok::Rune | Tok::RawStr) && !last.bad);
        if open {
            self.tokens.toks.push(Token {
                kind: Tok::Rune,
                start: start as u32,
                end: end as u32,
                line: self.line,
                bad: false,
            });
        }
        open
    }

    fn comment(&mut self, end: usize) {
        self.tokens.extras.push(Extra {
            kind: "comment",
            start: self.pos as u32,
            end: end as u32,
            line: self.line,
        });
        self.pos = end;
    }

    /// Where the line ends that holds this place, in front of its line break.
    fn line_end(&self, from: usize) -> usize {
        let rest = &self.src[from..];
        let end = from + memchr::memchr(b'\n', rest).unwrap_or(rest.len());
        end - usize::from(end > from && self.src[end - 1] == b'\r')
    }

    /// A preprocessor line with the lines that a backslash adds.
    fn directive(&mut self) {
        let (start, line) = (self.pos, self.line);
        let mut end = self.line_end(start);
        while self.src[start..end].ends_with(b"\\") {
            let next = memchr::memchr(b'\n', &self.src[end..]).map_or(end, |at| end + at + 1);
            if next == end || next >= self.src.len() {
                break;
            }
            self.line += 1;
            end = self.line_end(next);
        }
        self.pos = end;
        let joined = self.joined;
        self.tokens.toks.push(Token {
            kind: Tok::RawStr,
            start: start as u32,
            end: end as u32,
            line,
            bad: false,
        });
        self.joined = joined;
        self.fresh = false;
    }

    /// The next piece of free form.
    fn step(&mut self) {
        let start = self.pos;
        match self.at(0) {
            b' ' | b'\t' | 0x0b | 0x0c => self.pos += 1,
            b'\r' if self.at(1) == b'\n' => {
                self.pos += 1;
                self.step();
            }
            b'\r' | b'\n' => {
                self.pos += 1;
                if !self.joined {
                    self.end_statement(self.pos, self.pos);
                }
                self.line += 1;
                self.fresh = true;
            }
            b'!' => {
                if !self.joined {
                    self.end_statement(start, start);
                }
                self.comment(self.line_end(start));
            }
            b'#' if self.fresh => self.directive(),
            b'&' => {
                let leads = self.joined && self.fresh;
                self.pos += 1;
                self.joined = !leads;
                self.fresh = false;
                let rest = &self.src[self.pos..self.line_end(self.pos)];
                let first = rest.iter().find(|byte| !matches!(byte, b' ' | b'\t'));
                if !leads && !matches!(first, None | Some(b'!')) {
                    self.push(Tok::Punct, start, true);
                }
            }
            b';' => self.semicolon(),
            _ => self.token(),
        }
    }

    /// `. AND.`: blanks mean nothing in fixed form.
    fn spaced_operator(&self) -> bool {
        self.form != Form::Free && matches!(self.at(1), b' ' | b'\t') && {
            let blanks = (1..).take_while(|&at| matches!(self.at(at), b' ' | b'\t'));
            self.at(1 + blanks.count()).is_ascii_alphabetic()
        }
    }

    fn blanks_of_operator(&mut self) {
        while self.form != Form::Free && matches!(self.at(0), b' ' | b'\t') {
            super::beyond_grammar();
            self.pos += 1;
        }
    }

    /// The next line of fixed form.
    fn fixed_line(&mut self) {
        let start = self.pos;
        let end = self.line_end(start);
        let next =
            memchr::memchr(b'\n', &self.src[start..]).map_or(self.src.len(), |at| start + at + 1);
        let text = &self.src[start..end];
        let blanks = text
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        let first = text.first().copied().unwrap_or(b' ');
        // `D` marks lines for debugging.
        let old = matches!(first, b'C' | b'c' | b'*')
            || matches!(first, b'D' | b'd') && matches!(text.get(1), None | Some(b' '));
        if blanks == text.len() {
            // A blank line belongs to nothing.
        } else if first == b'#' {
            self.end_statement(self.ends, self.ends);
            self.directive();
            let last = self.pos;
            self.pos =
                memchr::memchr(b'\n', &self.src[last..]).map_or(self.src.len(), |at| last + at + 1);
            self.line += 1;
            return;
        } else if old || text[blanks] == b'!' && blanks != 5 {
            if old {
                super::beyond_grammar();
            } else {
                self.pos += blanks;
            }
            self.comment(end);
        } else {
            let (body, continues) = self.body(start, end);
            if continues {
                super::beyond_grammar();
            } else {
                self.end_statement(self.ends, self.ends);
                self.pos = start;
                self.limit = body;
                while self.pos < body && !self.bad {
                    if matches!(self.at(0), b' ' | b'\t') {
                        self.pos += 1;
                    } else {
                        self.token();
                    }
                }
            }
            self.ends = next;
            self.statement_text(body, end);
        }
        if !self.bad {
            // A text may have taken lines with it.
            if self.pos < next {
                self.pos = next;
            } else {
                let last = self.pos;
                self.pos = memchr::memchr(b'\n', &self.src[last..])
                    .map_or(self.src.len(), |at| last + at + 1);
                self.ends = self.pos;
            }
            self.line += 1;
        }
    }

    /// Where the statement starts on a line of fixed form, and whether the line goes on with the one
    /// in front.
    fn body(&self, start: usize, end: usize) -> (usize, bool) {
        let label = &self.src[start..end.min(start + 6)];
        if let Some(tab) = label.iter().position(|&byte| byte == b'\t') {
            let mark = self.src.get(start + tab + 1).copied().unwrap_or(b' ');
            let continues = matches!(mark, b'1'..=b'9');
            return (start + tab + 1 + usize::from(continues), continues);
        }
        let continues = label.len() == 6 && !matches!(label[5], b' ' | b'0');
        (start + label.len(), continues)
    }

    /// Reads the columns 7 to 72 of a line.
    fn statement_text(&mut self, body: usize, end: usize) {
        self.pos = body;
        self.limit = self.last_column(body, end);
        while self.pos < self.limit && !self.bad {
            match self.at(0) {
                b' ' | b'\t' | 0x0b | 0x0c => self.pos += 1,
                b'!' => {
                    self.ends = self.pos;
                    self.comment(end);
                }
                b';' => self.semicolon(),
                _ => self.token(),
            }
        }
    }

    fn last_column(&self, body: usize, end: usize) -> usize {
        let start = memchr::memrchr(b'\n', &self.src[..body]).map_or(0, |at| at + 1);
        let limit = end.min(start + 72).max(body.min(end));
        if self.form == Form::Wide || limit == end {
            return end;
        }
        if !self.src[limit..end].trim_ascii().is_empty() {
            super::beyond_grammar();
        }
        limit
    }

    fn token(&mut self) {
        let start = self.pos;
        match self.at(0) {
            b'\'' | b'"' => self.quoted(),
            b'0'..=b'9' => self.number(),
            b'.' if self.at(1).is_ascii_digit() => self.number(),
            b'.' if self.at(1).is_ascii_alphabetic() || self.spaced_operator() => {
                self.pos += 1;
                self.blanks_of_operator();
                while self.at(0).is_ascii_alphanumeric() || self.at(0) == b'_' {
                    self.pos += 1;
                }
                self.blanks_of_operator();
                let closed = self.at(0) == b'.';
                self.pos += usize::from(closed);
                self.push(Tok::Punct, start, !closed);
            }
            byte if is_start(byte) => {
                while is_part(self.at(0)) {
                    self.pos += 1;
                }
                self.push(Tok::Word, start, false);
            }
            byte => {
                let rest = &self.src[start..self.limit];
                let sign = SIGNS.iter().find(|sign| rest.starts_with(sign.as_bytes()));
                self.pos += sign.map_or(1, |sign| sign.len());
                let known = b"()[],:=<>+-*/%?.@".contains(&byte);
                self.push(Tok::Punct, start, !known);
            }
        }
    }

    /// `'text'` with a doubled quote for a quote; `&` or column 72 carries it to the next line.
    fn quoted(&mut self) {
        let (start, line, quote) = (self.pos, self.line, self.at(0));
        self.pos += 1;
        loop {
            if self.pos >= self.limit {
                if self.form != Form::Free && self.next_line() {
                    continue;
                }
                return self.push(Tok::Str, start, true);
            }
            let byte = self.at(0);
            self.pos += 1;
            if byte == quote {
                if self.at(0) != quote {
                    let last = std::mem::replace(&mut self.line, line);
                    self.push(Tok::Str, start, false);
                    self.line = last;
                    return;
                }
                self.pos += 1;
            } else if byte == b'\n' {
                return self.push(Tok::Str, start, true);
            } else if byte == b'&' && self.form == Form::Free {
                self.carry();
            }
        }
    }

    /// Behind `&` in a text of free form: goes on behind the `&` of the next line, if the line ends
    /// here.
    fn carry(&mut self) {
        let end = self.line_end(self.pos);
        if !self.src[self.pos..end].trim_ascii().is_empty() {
            return;
        }
        let mut at = end;
        while at < self.src.len() && self.src[at].is_ascii_whitespace() {
            self.line += u32::from(self.src[at] == b'\n');
            at += 1;
        }
        at += usize::from(self.src.get(at) == Some(&b'&'));
        self.pos = at;
    }

    /// Moves to the text of the next line of fixed form, if that goes on with this one.
    fn next_line(&mut self) -> bool {
        let Some(from) = memchr::memchr(b'\n', &self.src[self.pos..]).map(|at| self.pos + at + 1)
        else {
            return false;
        };
        let end = self.line_end(from);
        let (body, continues) = self.body(from, end);
        if continues {
            super::beyond_grammar();
            self.line += 1;
            self.pos = body;
            self.limit = self.last_column(body, end);
        }
        continues
    }

    /// `12`, `1.5e-3`, `.5d0`, `1.`; `1.eq.2` holds no fraction. `3habc` is a text.
    fn number(&mut self) {
        let start = self.pos;
        while self.at(0).is_ascii_digit() {
            self.pos += 1;
        }
        if matches!(self.at(0), b'h' | b'H') {
            let digits = std::str::from_utf8(&self.src[start..self.pos]).unwrap_or_default();
            let count = usize::from(digits.parse::<u16>().unwrap_or(0));
            let (from, to) = (self.pos + 1, self.pos + 1 + count);
            let whole = count > 0 && to <= self.limit && !self.src[from..to].contains(&b'\n');
            if whole {
                self.pos = to;
                return self.push(Tok::Str, start, false);
            }
        }
        let exponent = |from: usize| -> usize {
            let sign = usize::from(matches!(self.at(from + 1), b'+' | b'-'));
            let marked = matches!(self.at(from), b'e' | b'E' | b'd' | b'D' | b'q' | b'Q');
            if marked && self.at(from + 1 + sign).is_ascii_digit() {
                from + 2 + sign
            } else {
                0
            }
        };
        let mut length = 0;
        if self.at(0) == b'.' {
            let behind = self.at(1);
            // `1.e5` is a number, `1.eq.2` a comparison.
            if behind.is_ascii_digit() || !behind.is_ascii_alphabetic() && behind != b'.' {
                length = 1;
                while self.at(length).is_ascii_digit() {
                    length += 1;
                }
                let mut behind = length;
                while self.form != Form::Free && self.at(behind) == b' ' {
                    behind += 1;
                }
                if behind > length && exponent(behind) > 0 {
                    // `1. E0`: blanks mean nothing in fixed form.
                    super::beyond_grammar();
                    length = behind;
                }
                length = exponent(length).max(length);
            } else {
                length = exponent(1);
            }
        } else {
            length = exponent(0).max(length);
        }
        self.pos += length;
        if length > 0 {
            while self.at(0).is_ascii_digit() {
                self.pos += 1;
            }
        }
        self.push(Tok::Number, start, false);
    }
}

/// The word of a preprocessor line: `ifdef` of `#  ifdef A`.
pub fn directive_word(line: &str) -> &str {
    let line = line.trim_start_matches('#').trim_start();
    let end = line
        .find(|ch: char| !ch.is_ascii_alphabetic())
        .unwrap_or(line.len());
    &line[..end]
}

/// The preprocessor takes this line.
pub fn is_directive(line: &str) -> bool {
    let word = directive_word(line);
    let rest = line.trim_start_matches('#').trim_start();
    let rest = rest.get(word.len()..).unwrap_or_default();
    let named = |rest: &str| -> Option<usize> {
        let name = rest.trim_start();
        let length = name
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(name.len());
        let blank = name.len() < rest.len() && name.starts_with(|ch: char| !ch.is_ascii_digit());
        (blank && length > 0).then(|| rest.len() - name.len() + length)
    };
    let is_comment = |rest: &str| {
        let rest = rest.trim();
        let whole = rest.starts_with("/*") && rest.find("*/") == Some(rest.len() - 2);
        rest.is_empty() || rest.starts_with("//") || whole
    };
    match word {
        "ifdef" | "ifndef" | "elifdef" | "elifndef" => {
            named(rest).is_some_and(|end| is_comment(&rest[end..]))
        }
        "define" => named(rest).is_some_and(|end| match rest[end..].strip_prefix('(') {
            Some(list) => list.find(')').is_some_and(|close| {
                list[..close]
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || " \t,_.".contains(ch))
            }),
            None => rest[end..].is_empty() || rest[end..].starts_with([' ', '\t']),
        }),
        "if" | "elif" => is_condition(rest),
        "else" | "endif" => {
            if !is_comment(rest) {
                super::beyond_grammar();
            }
            rest.is_empty() || rest.starts_with([' ', '\t', '/'])
        }
        _ => true,
    }
}

/// `defined(A) && B > 1`: operands with signs between them in balanced brackets.
fn is_condition(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut at, mut depth, mut value) = (0, 0_usize, false);
    while let Some(&byte) = bytes.get(at) {
        let rest = &bytes[at..];
        let mut length = 1;
        match byte {
            b' ' | b'\t' | b'\\' | b'\r' | b'\n' => {}
            b'/' if rest.starts_with(b"//") => break,
            b'/' if rest.starts_with(b"/*") => {
                let Some(close) = memchr::memmem::find(rest, b"*/") else {
                    return false;
                };
                length = close + 2;
            }
            // A name in front of a bracket is a macro.
            b'(' => {
                depth += 1;
                value = false;
            }
            b')' if value && depth > 0 => depth -= 1,
            _ if is_part(byte) => {
                // Two operands need a sign between them.
                if value {
                    return false;
                }
                let word = |from: usize| {
                    let parts = rest[from..].iter();
                    from + parts.take_while(|byte| is_part(**byte)).count()
                };
                let blanks = |from: usize| {
                    let parts = rest[from..].iter();
                    from + parts
                        .take_while(|byte| matches!(byte, b' ' | b'\t'))
                        .count()
                };
                length = word(0);
                // `defined A`, `defined(A)`
                if &rest[..length] == b"defined" {
                    let open = blanks(length);
                    let bracket = rest.get(open) == Some(&b'(');
                    let name = blanks(open + usize::from(bracket));
                    length = word(name);
                    let close = blanks(length);
                    if length == name || bracket && rest.get(close) != Some(&b')') {
                        return false;
                    }
                    if bracket {
                        length = close + 1;
                    }
                }
                value = true;
            }
            b'!' | b'~' | b'-' | b'+' if !value => {}
            _ if value => {
                let known = [
                    "&&", "||", "==", "!=", ">=", "<=", "<<", ">>", "+", "-", "*", "/", "%", "|",
                    "^", "&", ">", "<", ",",
                ];
                let sign = known.iter().find(|sign| rest.starts_with(sign.as_bytes()));
                let Some(sign) = sign else {
                    return false;
                };
                // A comma stands between the arguments of a macro.
                if *sign == "," && depth == 0 {
                    return false;
                }
                length = sign.len();
                value = false;
            }
            _ => return false,
        }
        at += length;
    }
    value && depth == 0
}

/// The conditions of a file in the order in which they open. The first choice keeps the first
/// branch without the lines of the preprocessor, the second one keeps nothing.
pub fn conditions(text: &str, tokens: &Tokens) -> Vec<Condition> {
    let mut all: Vec<Condition> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    // A statement goes on across the line of the preprocessor.
    let mut inside = false;
    for token in &tokens.toks {
        if token.kind != Tok::RawStr {
            inside = token.kind != Tok::Rune;
            continue;
        }
        let line = text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default();
        match directive_word(line) {
            "if" | "ifdef" | "ifndef" => {
                open.push(all.len());
                all.push(Condition {
                    start: token.start,
                    choices: vec![
                        vec![(token.start, token.end), (u32::MAX, u32::MAX)],
                        vec![(token.start, u32::MAX)],
                    ],
                    several: true,
                    cuts: inside,
                    key: text[token.start as usize..token.end as usize]
                        .trim()
                        .to_ascii_lowercase(),
                });
            }
            "else" | "elif" | "elifdef" | "elifndef" => {
                if let Some(&at) = open.last()
                    && let Some(rest) = all[at].choices[0].last_mut()
                {
                    rest.0 = rest.0.min(token.start);
                }
            }
            "endif" => {
                if let Some(at) = open.pop() {
                    let condition = &mut all[at];
                    condition.cuts |= inside;
                    if let Some(rest) = condition.choices[0].last_mut() {
                        rest.0 = rest.0.min(token.start);
                        rest.1 = token.end;
                    }
                    condition.choices[1] = vec![(condition.start, token.end)];
                }
            }
            _ => {}
        }
    }
    all
}
