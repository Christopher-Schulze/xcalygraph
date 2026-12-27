//! Tokens of Ruby. What a sign means depends on what stands in front of it: `/` divides behind a
//! value and opens a pattern elsewhere, `:` starts a symbol, `<<~SQL` a text whose lines follow
//! below. The state after each token (`State`) decides, as in the lexer of the language.
//!
//! A text with `#{..}` in it is cut there: the first part ends with `#{`, the tokens of the
//! expression follow, and the next part starts with `}`. The lines of a `<<~SQL` text come
//! directly behind their opener, so they stand in front of the rest of its line.

use super::lexer::{Tok, Token};

/// What the next token can be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// A value: behind an operator, a keyword or a line break.
    Begin,
    /// An operator: behind a value.
    End,
    /// Either: behind a name that can be a call without parentheses.
    Name,
    /// The name of a method: behind `def`, `alias` and `undef`.
    Definition,
    /// The name of a method: behind `.`.
    Member,
    /// `<<` in `class << self`.
    Class,
}

/// A text that is open.
#[derive(Clone, Copy)]
struct Text {
    open: u8,
    close: u8,
    depth: u32,
    /// `#{..}` counts.
    expands: bool,
    pattern: bool,
    lines: Option<Lines>,
}

/// The lines of a `<<~SQL` text.
#[derive(Clone, Copy)]
struct Lines {
    /// The byte behind the closing word.
    end: usize,
    /// The rest of the line of the opener.
    rest: usize,
    rest_line: u32,
    /// Where the source goes on behind that rest.
    below: (usize, u32),
}

/// Names of methods that are signs, longest first.
pub const OPERATORS: [&str; 28] = [
    "[]=", "<=>", "===", "[]", "==", "=~", "!~", "!=", "**", "+@", "-@", "~@", "!@", "<<", ">>",
    "<=", ">=", "|", "^", "&", "<", ">", "+", "-", "*", "/", "%", "!",
];

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    state: State,
    texts: Vec<Text>,
    /// Open braces in each open expression of a text.
    braces: Vec<u32>,
    /// Where the lines below the current one go on when a `<<~SQL` text takes some.
    below: Option<(usize, u32)>,
    /// Names that `alias` still expects.
    names: u32,
    tokens: Vec<Token>,
}

/// The tokens of `src`, comments and line breaks included. An unfinished text is a `bad` token.
pub fn tokens(src: &[u8]) -> Vec<Token> {
    let mut reader = Reader {
        src,
        pos: 0,
        line: 1,
        state: State::Begin,
        texts: Vec::new(),
        braces: Vec::new(),
        below: None,
        names: 0,
        tokens: Vec::with_capacity(src.len() / 4),
    };
    while reader.pos < src.len() && !reader.tokens.last().is_some_and(|token| token.bad) {
        if reader.texts.len() > reader.braces.len() {
            reader.text(reader.pos);
        } else {
            reader.token();
        }
    }
    if !reader.texts.is_empty()
        && let Some(last) = reader.tokens.last_mut()
    {
        last.bad = true;
    }
    reader.tokens
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn closing(open: u8) -> u8 {
    match open {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'<' => b'>',
        other => other,
    }
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    /// Emits the bytes from `start` to the current place.
    fn push(&mut self, kind: Tok, start: usize, line: u32, state: State) {
        self.tokens.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            bad: false,
        });
        self.state = state;
        if state == State::End && self.names > 0 {
            self.names -= 1;
            if self.names > 0 {
                self.state = State::Definition;
            }
        }
    }

    fn sign(&mut self, length: usize, state: State) {
        for _ in 0..length {
            let start = self.pos;
            self.pos += 1;
            self.push(Tok::Punct, start, self.line, state);
        }
    }

    fn blank_before(&self) -> bool {
        self.pos == 0 || self.src[self.pos - 1].is_ascii_whitespace()
    }

    /// A sign that is also an operator starts a value here: `puts -1`, `puts /a/`, but `a - 1`.
    fn starts_value(&self) -> bool {
        match self.state {
            State::Begin => true,
            State::Name => {
                self.blank_before() && !self.at(1).is_ascii_whitespace() && self.at(1) != 0
            }
            _ => false,
        }
    }

    fn token(&mut self) {
        let start = self.pos;
        let byte = self.at(0);
        if matches!(self.state, State::Definition | State::Member)
            && !matches!(byte, b'(' | b';' | b'#' | b'.' | b':' | b'\\')
            && !byte.is_ascii_whitespace()
            && !is_start(byte)
            && let Some(name) = OPERATORS
                .iter()
                .chain(&["~", "`"])
                .find(|name| self.src[self.pos..].starts_with(name.as_bytes()))
        {
            // `def ==(row)`, `row.<=>(other)`
            self.pos += name.len();
            return self.push(Tok::Rune, start, self.line, State::End);
        }
        match byte {
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
            b'\n' => {
                self.sign(1, State::Begin);
                self.line += 1;
                if let Some((pos, line)) = self.below.take() {
                    (self.pos, self.line) = (pos, line);
                }
            }
            b'\\' if self.at(1) == b'\n' || self.at(1) == b'\r' && self.at(2) == b'\n' => {
                self.pos += if self.at(1) == b'\r' { 3 } else { 2 };
                self.line += 1;
            }
            b'#' => {
                while self.pos < self.src.len() && self.at(0) != b'\n' {
                    self.pos += 1;
                }
                self.push(Tok::LineComment, start, self.line, self.state);
            }
            b'=' if self.starts_line() && self.src[start..].starts_with(b"=begin") => {
                self.comment_lines();
            }
            b'_' if self.starts_line()
                && self.src[start..].starts_with(b"__END__")
                && matches!(self.at(7), 0 | b'\n' | b'\r') =>
            {
                self.pos = self.src.len();
            }
            b'"' | b'`' => {
                self.pos += 1;
                self.open_text(start, byte, true, false);
            }
            b'\'' => {
                self.pos += 1;
                self.plain_text(start, b'\'', b'\'', Tok::Str);
            }
            b'/' if self.starts_value() && !(self.state == State::Name && self.at(1) == b'=') => {
                self.pos += 1;
                self.open_text(start, b'/', true, true);
            }
            b'%' if self.starts_value() && self.percent(start) => {}
            b'<' if self.at(1) == b'<' && self.lines_below(start) => {}
            b'?' if self.character(start) => {}
            b':' => self.colon(start),
            b'0'..=b'9' => self.number(start),
            b'@' | b'$' => self.variable(start),
            _ if is_start(byte) => self.word(start),
            b'{' => {
                if let Some(depth) = self.braces.last_mut() {
                    *depth += 1;
                }
                self.sign(1, State::Begin);
            }
            b'}' => {
                if let Some(depth) = self.braces.last_mut() {
                    *depth -= 1;
                    if *depth == 0 {
                        self.braces.pop();
                        self.pos += 1;
                        return self.text(start);
                    }
                }
                self.sign(1, State::End);
            }
            b')' | b']' => self.sign(1, State::End),
            b'.' => {
                let dots = self.src[start..]
                    .iter()
                    .take(3)
                    .take_while(|byte| **byte == b'.')
                    .count();
                self.sign(
                    dots,
                    if dots == 1 {
                        State::Member
                    } else {
                        State::Begin
                    },
                );
            }
            b'&' if self.at(1) == b'.' => self.sign(2, State::Member),
            _ => self.sign(1, State::Begin),
        }
    }

    fn starts_line(&self) -> bool {
        self.pos == 0 || self.src[self.pos - 1] == b'\n'
    }

    /// `=begin` to `=end`.
    fn comment_lines(&mut self) {
        let (start, line) = (self.pos, self.line);
        let mut closed = false;
        while self.pos < self.src.len() {
            let row = self.pos;
            while self.pos < self.src.len() && self.at(0) != b'\n' {
                self.pos += 1;
            }
            if row > start && self.src[row..].starts_with(b"=end") {
                closed = true;
                break;
            }
            self.pos += 1;
            self.line += 1;
        }
        self.pos = self.pos.min(self.src.len());
        self.push(Tok::BlockComment, start, line, self.state);
        if !closed && let Some(last) = self.tokens.last_mut() {
            last.bad = true;
        }
    }

    fn open_text(&mut self, start: usize, open: u8, expands: bool, pattern: bool) {
        self.texts.push(Text {
            open,
            close: closing(open),
            depth: 0,
            expands,
            pattern,
            lines: None,
        });
        self.text(start);
    }

    /// The part of the open text from `start` up to its end or the next `#{`.
    fn text(&mut self, start: usize) {
        let Some(mut text) = self.texts.last().copied() else {
            return;
        };
        let line = self.line;
        let first = start == self.pos || self.src[start] != b'}' || self.pos != start + 1;
        let kind = if text.pattern && first {
            Tok::Regex
        } else if text.lines.is_some() && first {
            Tok::RawStr
        } else {
            Tok::Str
        };
        let end = text.lines.map_or(self.src.len(), |lines| lines.end);
        while self.pos < end {
            let byte = self.at(0);
            self.line += u32::from(byte == b'\n');
            match byte {
                b'\\' => {
                    self.line += u32::from(self.at(1) == b'\n');
                    self.pos += 2;
                    continue;
                }
                b'#' if text.expands && self.at(1) == b'{' => {
                    self.pos += 2;
                    if let Some(open) = self.texts.last_mut() {
                        *open = text;
                    }
                    self.braces.push(1);
                    return self.push(kind, start, line, State::Begin);
                }
                _ => self.pos += 1,
            }
            if text.lines.is_some() {
                continue;
            }
            if byte == text.close && text.depth == 0 {
                while text.pattern && self.at(0).is_ascii_lowercase() {
                    self.pos += 1;
                }
                self.texts.pop();
                return self.push(kind, start, line, State::End);
            }
            if byte == text.close {
                text.depth -= 1;
            } else if byte == text.open {
                text.depth += 1;
            }
        }
        self.pos = end;
        if let Some(lines) = text.lines {
            self.texts.pop();
            self.push(kind, start, line, State::End);
            (self.pos, self.line) = (lines.rest, lines.rest_line);
            self.below = Some(lines.below);
        } else {
            // Not closed: the caller marks the token.
            self.push(kind, start, line, State::End);
        }
    }

    /// A text without expressions as one token.
    fn plain_text(&mut self, start: usize, open: u8, close: u8, kind: Tok) {
        let line = self.line;
        let mut depth = 0u32;
        while self.pos < self.src.len() {
            let byte = self.at(0);
            self.line += u32::from(byte == b'\n');
            self.pos += 1;
            if byte == b'\\' {
                self.line += u32::from(self.at(0) == b'\n');
                self.pos += 1;
            } else if byte == close && depth == 0 {
                return self.push(kind, start, line, State::End);
            } else if byte == close {
                depth -= 1;
            } else if byte == open {
                depth += 1;
            }
        }
        self.pos = self.src.len();
        self.push(kind, start, line, State::End);
        if let Some(last) = self.tokens.last_mut() {
            last.bad = true;
        }
    }

    /// `%w(a b)`, `%r{..}`, `%(..)`
    fn percent(&mut self, start: usize) -> bool {
        let letter = self.at(1);
        let named = b"qQwWiIrxs".contains(&letter);
        let open = if named { self.at(2) } else { letter };
        if open == 0
            || open.is_ascii_alphanumeric()
            || open.is_ascii_whitespace()
            || open >= 0x80
            || self.state == State::Name && open == b'='
        {
            return false;
        }
        self.pos += 2 + usize::from(named);
        if matches!(letter, b'q' | b'w' | b'i' | b's') {
            self.plain_text(start, open, closing(open), Tok::RawStr);
        } else {
            self.open_text(start, open, true, letter == b'r');
        }
        true
    }

    /// `<<~SQL`, `<<-'SQL'` or `<<SQL`, whose lines stand below.
    fn lines_below(&mut self, start: usize) -> bool {
        let spaced = self.state == State::Name && self.blank_before();
        if self.state != State::Begin && !spaced {
            return false;
        }
        let indented = matches!(self.at(2), b'~' | b'-');
        let mut at = self.pos + 2 + usize::from(indented);
        let quote = self
            .src
            .get(at)
            .copied()
            .filter(|byte| b"'\"`".contains(byte));
        at += usize::from(quote.is_some());
        let from = at;
        while self.src.get(at).is_some_and(|&byte| match quote {
            Some(quote) => byte != quote && byte != b'\n',
            None => is_part(byte),
        }) {
            at += 1;
        }
        let word = &self.src[from..at];
        if word.is_empty() || quote.is_none() && word[0].is_ascii_digit() {
            return false;
        }
        at += usize::from(quote.is_some());
        let (mut row, mut row_line) = match self.below {
            Some(below) => below,
            None => {
                let rest = &self.src[at..];
                let Some(next) = rest.iter().position(|&byte| byte == b'\n') else {
                    return false;
                };
                (at + next + 1, self.line + 1)
            }
        };
        let (first, first_line) = (row, row_line);
        loop {
            if row >= self.src.len() {
                // `rows <<ROW` appends when no line closes it.
                return false;
            }
            let end = self.src[row..]
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(self.src.len(), |length| row + length);
            let mut closes = self.src[row..end]
                .strip_suffix(b"\r")
                .unwrap_or(&self.src[row..end]);
            if indented {
                closes = closes.trim_ascii_start();
            }
            row_line += 1;
            if closes == word {
                self.pos = at;
                self.push(Tok::RawStr, start, self.line, State::End);
                self.texts.push(Text {
                    open: 0,
                    close: 0,
                    depth: 0,
                    expands: quote != Some(b'\''),
                    pattern: false,
                    lines: Some(Lines {
                        end,
                        rest: at,
                        rest_line: self.line,
                        below: ((end + 1).min(self.src.len()), row_line),
                    }),
                });
                // Line breaks in its expressions are ordinary ones.
                self.below = None;
                (self.pos, self.line) = (first, first_line);
                return true;
            }
            row = end + 1;
        }
    }

    /// `?a` and `?\n` are characters where a value can start.
    fn character(&mut self, start: usize) -> bool {
        let next = self.at(1);
        if !self.starts_value() || next == 0 || next.is_ascii_whitespace() {
            return false;
        }
        let width = match next {
            b'\\' => 3,
            0xf0.. => 5,
            0xe0.. => 4,
            0xc0.. => 3,
            _ => 2,
        };
        if next != b'\\' && is_part(next) && is_part(self.at(width)) {
            return false;
        }
        self.pos = (self.pos + width).min(self.src.len());
        if next == b'\\' {
            // `?\C-a`, `?\u{41}`
            while is_part(self.at(0)) || matches!(self.at(0), b'-' | b'{' | b'}') {
                self.pos += 1;
            }
        }
        self.push(Tok::RawStr, start, self.line, State::End);
        true
    }

    /// `::`, a symbol, or the sign behind a key or in `a ? b : c`.
    fn colon(&mut self, start: usize) {
        if self.at(1) == b':' {
            let leads = self.starts_value();
            return self.sign(2, if leads { State::Begin } else { State::Member });
        }
        let next = self.at(1);
        let symbol = match self.state {
            State::Begin | State::Definition => true,
            State::Name => self.blank_before(),
            _ => false,
        };
        if !symbol || next == 0 || next.is_ascii_whitespace() {
            return self.sign(1, State::Begin);
        }
        if next == b'"' {
            self.pos += 2;
            return self.open_text(start, b'"', true, false);
        }
        if next == b'\'' {
            self.pos += 2;
            return self.plain_text(start, b'\'', b'\'', Tok::Str);
        }
        if is_start(next) {
            let mut end = start + 1;
            while self.src.get(end).is_some_and(|&byte| is_part(byte)) {
                end += 1;
            }
            let sets = self.src.get(end) == Some(&b'=')
                && !matches!(self.src.get(end + 1), Some(b'~' | b'>' | b'='));
            if sets {
                // `:name=`
                self.pos = end + 1;
                return self.push(Tok::Rune, start, self.line, State::End);
            }
            self.sign(1, State::Member);
            let word = self.pos;
            self.pos = end;
            if matches!(self.at(0), b'?' | b'!') && self.at(1) != b'=' {
                self.pos += 1;
            }
            return self.push(Tok::Word, word, self.line, State::End);
        }
        if matches!(next, b'@' | b'$') {
            self.sign(1, State::Begin);
            return self.variable(start + 1);
        }
        let name = OPERATORS
            .iter()
            .chain(&["~", "`"])
            .find(|name| self.src[start + 1..].starts_with(name.as_bytes()));
        match name {
            Some(name) => {
                self.pos += 1 + name.len();
                self.push(Tok::Rune, start, self.line, State::End);
            }
            None => self.sign(1, State::Begin),
        }
    }

    fn number(&mut self, start: usize) {
        let based =
            self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X' | b'b' | b'B' | b'o' | b'O');
        self.pos += 1;
        loop {
            let byte = self.at(0);
            let exponent = !based && matches!(byte, b'e' | b'E');
            if exponent && matches!(self.at(1), b'+' | b'-') && self.at(2).is_ascii_digit() {
                self.pos += 2;
            } else if byte.is_ascii_alphanumeric()
                || byte == b'_'
                || byte == b'.' && !based && self.at(1).is_ascii_digit()
            {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.push(Tok::Number, start, self.line, State::End);
    }

    /// `@row`, `@@rows`, `$stdout`, `$1`, `$!`
    fn variable(&mut self, start: usize) {
        self.pos = start + 1;
        if self.src[start] == b'@' {
            self.pos += usize::from(self.at(0) == b'@');
        } else if self.at(0) == b'-' {
            self.pos += 1;
        } else if b"!@&`'+~=/\\,;.<>*$?:\"".contains(&self.at(0)) {
            self.pos += 1;
            return self.push(Tok::Word, start, self.line, State::End);
        }
        if self.src[start] == b'$' && self.at(0).is_ascii_digit() {
            while self.at(0).is_ascii_digit() {
                self.pos += 1;
            }
            return self.push(Tok::Word, start, self.line, State::End);
        }
        let named = is_start(self.at(0)) || self.src[self.pos - 1] == b'-' && is_part(self.at(0));
        while is_part(self.at(0)) {
            self.pos += 1;
        }
        self.push(Tok::Word, start, self.line, State::End);
        if !named && let Some(last) = self.tokens.last_mut() {
            last.bad = true;
        }
    }

    fn word(&mut self, start: usize) {
        while is_part(self.at(0)) {
            self.pos += 1;
        }
        let ends = matches!(self.at(0), b'?' | b'!')
            && (self.at(1) != b'=' || matches!(self.at(2), b'=' | b'~' | b'>'))
            && !(self.at(0) == b'?' && self.at(1) == b':' && self.at(2) == b':');
        if ends {
            self.pos += 1;
        }
        let word = &self.src[start..self.pos];
        if word == b"alias" && matches!(self.state, State::Begin) {
            self.names = 2;
        }
        let key = self.at(0) == b':' && self.at(1) != b':';
        let state = match (self.state, word) {
            (State::Member, _) => State::Name,
            (State::Definition, _) => {
                // `def self.load`
                if self.at(0) == b'.' {
                    self.push(Tok::Word, start, self.line, State::Definition);
                    return self.sign(1, State::Definition);
                }
                State::End
            }
            _ if key => State::End,
            (_, b"end" | b"self" | b"true" | b"false" | b"nil" | b"redo" | b"retry") => State::End,
            (_, b"__FILE__" | b"__LINE__" | b"__ENCODING__") => State::End,
            (_, b"def" | b"alias" | b"undef") => State::Definition,
            (_, b"class") => State::Class,
            (
                _,
                b"if" | b"unless" | b"while" | b"until" | b"and" | b"or" | b"not" | b"return"
                | b"when" | b"in" | b"case" | b"then" | b"do" | b"else" | b"elsif" | b"begin"
                | b"ensure" | b"rescue" | b"break" | b"next" | b"module" | b"for",
            ) => State::Begin,
            _ => State::Name,
        };
        self.push(Tok::Word, start, self.line, state);
    }
}

#[cfg(test)]
mod tests {
    use super::{Tok, tokens};

    fn texts(source: &str) -> Vec<&str> {
        tokens(source.as_bytes())
            .iter()
            .filter(|token| token.kind != Tok::LineComment)
            .map(|token| &source[token.start as usize..token.end as usize])
            .filter(|text| *text != "\n")
            .collect()
    }

    #[test]
    fn the_token_in_front_decides() {
        for (source, expected) in [
            ("a / b / c", vec!["a", "/", "b", "/", "c"]),
            ("a /b/", vec!["a", "/b/"]),
            ("x = /[a]#{y}\\//i", vec!["x", "=", "/[a]#{", "y", "}\\//i"]),
            ("a % b", vec!["a", "%", "b"]),
            ("a = %w[b [c] d]", vec!["a", "=", "%w[b [c] d]"]),
            ("%Q(a (b) #{c})", vec!["%Q(a (b) #{", "c", "})"]),
            ("x ? 1 : 2", vec!["x", "?", "1", ":", "2"]),
            ("x = ?a", vec!["x", "=", "?a"]),
            ("a ? b : :c", vec!["a", "?", "b", ":", ":", "c"]),
            (
                "f :[]=, :a?, :b=",
                vec!["f", ":[]=", ",", ":", "a?", ",", ":b="],
            ),
            ("{ if: 1 }", vec!["{", "if", ":", "1", "}"]),
            ("alias a? ==", vec!["alias", "a?", "=="]),
            ("alias :a :[]", vec!["alias", ":", "a", ":[]"]),
            ("def ==(o)", vec!["def", "==", "(", "o", ")"]),
            (
                "def self./(o)",
                vec!["def", "self", ".", "/", "(", "o", ")"],
            ),
            ("a.class / 2", vec!["a", ".", "class", "/", "2"]),
            ("a << B", vec!["a", "<", "<", "B"]),
            ("class << self", vec!["class", "<", "<", "self"]),
            ("a != b", vec!["a", "!", "=", "b"]),
            ("1..2.5", vec!["1", ".", ".", "2.5"]),
            (
                "\"a#{\"b#{c}\"}d\"",
                vec!["\"a#{", "\"b#{", "c", "}\"", "}d\""],
            ),
        ] {
            assert_eq!(texts(source), expected, "{source}");
        }
    }

    #[test]
    fn lines_below_follow_their_opener() {
        let source = "f(<<~A, <<-'B', 1)\n  a #{x}\n  A\n b #{y}\n B\nz\n";
        assert_eq!(
            texts(source),
            [
                "f",
                "(",
                "<<~A",
                "  a #{",
                "x",
                "}\n  A",
                ",",
                "<<-'B'",
                " b #{y}\n B",
                ",",
                "1",
                ")",
                "z"
            ]
        );
        assert_eq!(
            texts("a <<~B\n #{c(\n1)}\nB\nd\n"),
            ["a", "<<~B", " #{", "c", "(", "1", ")", "}\nB", "d"]
        );
        let lines: Vec<u32> = tokens(source.as_bytes())
            .iter()
            .filter(|token| token.kind == Tok::Word)
            .map(|token| token.line)
            .collect();
        assert_eq!(lines, [1, 2, 6]);
    }

    /// Cut code ends, and a text that is not closed is marked.
    #[test]
    fn cut_code_ends() {
        let source =
            "x = \"a#{b(<<~C)}\"\n c #{1}\nC\n%w(a b) =~ /d/ ? :\"e\" : ?f\n=begin\n=end\n";
        for end in 0..=source.len() {
            tokens(&source.as_bytes()[..end]);
        }
        assert!(tokens(b"x = \"a").last().is_some_and(|token| token.bad));
        assert!(tokens(b"x = %w(a").last().is_some_and(|token| token.bad));
    }
}
