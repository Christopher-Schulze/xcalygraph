//! Tokens of Delphi and Free Pascal. Comments and compiler directives are extras; both branches of
//! `{$ifdef}` stay, and `conditions` tells where they stand.

use super::lexer::{Tok, Token};
use super::tree::{Condition, Extra, Tokens};
use crate::extract::operators::Operators;

/// Signs of several bytes.
static SIGNS: Operators =
    Operators::new(&[":=", "<>", "<=", ">=", "..", "+=", "-=", "*=", "/=", "**"]);

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    tokens: Tokens,
    /// Inside of `asm .. end`, where every byte may stand.
    assembly: bool,
    /// Free Pascal nests `{ .. { .. } .. }`, Delphi does not.
    nests: bool,
    bad: bool,
}

/// The tokens of `src`. An unfinished text or comment and a stray byte are `bad` tokens, behind
/// which nothing follows.
pub fn tokens(src: &[u8]) -> Tokens {
    let mut reader = Reader {
        src,
        pos: if src.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        },
        line: 1,
        tokens: Tokens {
            toks: Vec::with_capacity(src.len() / 5),
            extras: Vec::new(),
        },
        assembly: false,
        nests: nests_comments(src),
        bad: false,
    };
    while reader.pos < src.len() && !reader.bad {
        reader.token();
    }
    reader.tokens
}

/// `{$mode objfpc}` and the other modes of Free Pascal, except for those that follow Delphi.
fn nests_comments(src: &[u8]) -> bool {
    memchr::memmem::find_iter(src, b"{$").any(|at| {
        let word = |from: usize, word: &[u8]| {
            src.get(from..from + word.len())
                .is_some_and(|found| found.eq_ignore_ascii_case(word))
        };
        word(at + 2, b"mode ") && !word(at + 7, b"delphi") && !word(at + 7, b"tp")
    })
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_part(byte: u8) -> bool {
    is_start(byte) || byte.is_ascii_digit()
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    fn push(&mut self, kind: Tok, start: usize, line: u32, bad: bool) {
        self.bad |= bad;
        self.tokens.toks.push(Token {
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
                self.line += 1;
                self.pos += 1;
            }
            // Old editors end a file with 0x1a.
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c | 0x1a => {
                if self.at(0) == 0x1a {
                    super::beyond_grammar();
                }
                self.pos += 1;
            }
            b'{' => self.comment(b"}", 1),
            b'(' if self.at(1) == b'*' => self.comment(b"*)", 2),
            b'/' if self.at(1) == b'/' => {
                let rest = &self.src[start..];
                self.pos = start + memchr::memchr(b'\n', rest).unwrap_or(rest.len());
                self.extra("comment", start, self.line);
            }
            b'0'..=b'9' if self.assembly => {
                self.pos += 1;
                self.push(Tok::Number, start, self.line, false);
            }
            byte if is_start(byte) => self.word(start),
            _ if self.assembly => {
                self.pos += 1;
                self.push(Tok::Punct, start, self.line, false);
            }
            b'\'' => self.quoted(),
            b'#' => self.character(),
            b'0'..=b'9' | b'$' | b'%' => self.number(),
            b'&' if self.at(1).is_ascii_digit() => self.number(),
            b'&' if is_start(self.at(1)) => {
                self.pos += 1;
                self.word(start);
            }
            byte => {
                let rest = &self.src[start..];
                let sign = SIGNS.first(rest);
                self.pos += sign.map_or(1, str::len);
                let known = b"()[];,.:=<>+-*/@^".contains(&byte);
                self.push(Tok::Punct, start, self.line, !known);
            }
        }
    }

    fn word(&mut self, start: usize) {
        let first = self.pos;
        while is_part(self.at(0)) {
            self.pos += 1;
        }
        let word = &self.src[start..self.pos];
        if !word.is_ascii() {
            super::beyond_grammar();
        }
        if self.assembly {
            // `@end` is a label.
            let label = first > 0 && self.src[first - 1] == b'@';
            self.assembly = label || !word.eq_ignore_ascii_case(b"end");
        } else if word.eq_ignore_ascii_case(b"asm") {
            let member = self.tokens.toks.last().is_some_and(|last| {
                last.kind == Tok::Punct && self.src[last.start as usize] == b'.'
            });
            self.assembly = !member;
        }
        self.push(Tok::Word, start, self.line, false);
    }

    fn extra(&mut self, kind: &'static str, start: usize, line: u32) {
        self.tokens.extras.push(Extra {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
        });
    }

    /// `{ .. }`, `(* .. *)` and the directive `{$ .. }`.
    fn comment(&mut self, close: &[u8], open: usize) {
        let (start, line) = (self.pos, self.line);
        let rest = &self.src[start + open..];
        let Some(mut length) = memchr::memmem::find(rest, close) else {
            self.pos = self.src.len();
            return self.push(Tok::BlockComment, start, line, true);
        };
        if self.nests && open == 1 && rest[..length].contains(&b'{') {
            let mut depth = 1;
            let nested = memchr::memchr2_iter(b'{', b'}', rest).find(|&at| {
                depth = if rest[at] == b'{' {
                    depth + 1
                } else {
                    depth - 1
                };
                depth == 0
            });
            if let Some(nested) = nested {
                super::beyond_grammar();
                length = nested;
            }
        }
        self.line += memchr::memchr_iter(b'\n', &rest[..length]).count() as u32;
        self.pos = start + open + length + close.len();
        let kind = if open == 1 && rest.first() == Some(&b'$') {
            "pp"
        } else {
            "comment"
        };
        self.extra(kind, start, line);
    }

    /// `'text'` with `''` for a quote, and the text of several lines between `'''`.
    fn quoted(&mut self) {
        let (start, line) = (self.pos, self.line);
        let quotes = self.src[start..]
            .iter()
            .take_while(|&&byte| byte == b'\'')
            .count();
        let behind = self.src[start + quotes..]
            .iter()
            .find(|byte| !matches!(byte, b' ' | b'\t' | b'\r'));
        if quotes >= 3 && quotes % 2 == 1 && behind == Some(&b'\n') {
            super::beyond_grammar();
            let fence = &self.src[start..start + quotes];
            let from = start + quotes;
            let Some(length) = memchr::memmem::find(&self.src[from..], fence) else {
                self.pos = self.src.len();
                return self.push(Tok::Str, start, line, true);
            };
            let text = &self.src[from..from + length];
            self.line += memchr::memchr_iter(b'\n', text).count() as u32;
            self.pos = from + length + quotes;
            return self.push(Tok::Str, start, line, false);
        }
        self.pos += 1;
        loop {
            match memchr::memchr2(b'\'', b'\n', &self.src[self.pos..]) {
                Some(at) if self.src[self.pos + at] == b'\'' => {
                    self.pos += at + 1;
                    if self.at(0) != b'\'' {
                        return self.push(Tok::Str, start, line, false);
                    }
                    self.pos += 1;
                }
                _ => return self.push(Tok::Str, start, line, true),
            }
        }
    }

    /// `#13`, `#$0D`
    fn character(&mut self) {
        let start = self.pos;
        self.pos += 1;
        let hexadecimal = self.at(0) == b'$';
        self.pos += usize::from(hexadecimal);
        let first = self.pos;
        while self.at(0).is_ascii_digit() || hexadecimal && self.at(0).is_ascii_hexdigit() {
            self.pos += 1;
        }
        self.push(Tok::Str, start, self.line, self.pos == first);
    }

    /// `12`, `1_000`, `2.5E-3`, `$FF`, `%101`, `&17`; `1..2` is a range.
    fn number(&mut self) {
        let start = self.pos;
        let base = self.at(0);
        if !base.is_ascii_digit() {
            self.pos += 1;
            let first = self.pos;
            let digit = |byte: u8| match base {
                b'$' => byte.is_ascii_hexdigit(),
                b'%' => matches!(byte, b'0' | b'1'),
                _ => matches!(byte, b'0'..=b'7'),
            };
            while digit(self.at(0)) || self.at(0) == b'_' {
                self.pos += 1;
            }
            let digits = &self.src[first..self.pos];
            if base != b'$' || digits.contains(&b'_') {
                super::beyond_grammar();
            }
            let bad = digits.is_empty() || is_part(self.at(0));
            return self.push(Tok::Number, start, self.line, bad);
        }
        self.digits();
        if self.at(0) == b'.' && self.at(1).is_ascii_digit() {
            self.pos += 1;
            self.digits();
        }
        if matches!(self.at(0), b'e' | b'E') {
            let sign = usize::from(matches!(self.at(1), b'+' | b'-'));
            if self.at(1 + sign).is_ascii_digit() {
                if self.at(0) == b'E' {
                    super::beyond_grammar();
                }
                self.pos += 1 + sign;
                self.digits();
            }
        }
        // `if a <> 0then`
        if is_part(self.at(0)) {
            super::beyond_grammar();
        }
        self.push(Tok::Number, start, self.line, false);
    }

    fn digits(&mut self) {
        while self.at(0).is_ascii_digit() || self.at(0) == b'_' {
            if self.at(0) == b'_' {
                super::beyond_grammar();
            }
            self.pos += 1;
        }
    }
}

/// Bytes of a branch that only stands in for a unit.
const MOST_OF_A_STUB: u32 = 40;

/// The conditions of a file in the order in which they open. Of several branches the first choice
/// keeps the first one, the second one the widest other, and the last one keeps none.
pub fn conditions(text: &str, tokens: &Tokens) -> Vec<Condition> {
    let mut starts: Vec<u32> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut branches: Vec<Vec<(u32, u32)>> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for extra in &tokens.extras {
        let written = text
            .get(extra.start as usize..extra.end as usize)
            .unwrap_or_default();
        let Some(directive) = written
            .strip_prefix("{$")
            .or_else(|| written.strip_prefix("(*$"))
        else {
            continue;
        };
        let end = directive
            .find(|ch: char| !ch.is_ascii_alphabetic())
            .unwrap_or(directive.len());
        let word = directive[..end].to_ascii_lowercase();
        let closes = matches!(word.as_str(), "endif" | "ifend" | "endc");
        match word.as_str() {
            "if" | "ifdef" | "ifndef" | "ifopt" => {
                open.push(branches.len());
                starts.push(extra.start);
                keys.push(
                    directive
                        .trim_end_matches(['}', ')', '*'])
                        .trim()
                        .to_ascii_lowercase(),
                );
                branches.push(vec![(extra.end, u32::MAX)]);
            }
            "else" | "elseif" | "elifdef" | "elifndef" | "elsec" | "endif" | "ifend" | "endc" => {
                let Some(&at) = open.last() else {
                    continue;
                };
                if let Some(last) = branches[at].last_mut() {
                    last.1 = extra.start;
                }
                if closes {
                    open.pop();
                } else {
                    branches[at].push((extra.end, u32::MAX));
                }
            }
            _ => {}
        }
    }
    let mut all: Vec<Condition> = Vec::with_capacity(branches.len());
    for (at, branches) in branches.into_iter().enumerate() {
        let several = branches.len() > 1;
        let mut choices = Vec::with_capacity(3);
        if several {
            let width = |branch: &(u32, u32)| branch.1.saturating_sub(branch.0);
            let kept = |index: usize| {
                let mut others = branches.clone();
                others.remove(index);
                others
            };
            let widest = (1..branches.len())
                .max_by_key(|&index| width(&branches[index]))
                .unwrap_or_default();
            choices.extend([kept(0), kept(widest)]);
            // `{$ifdef NONE} implementation {$else}` and the whole unit behind it
            if width(&branches[widest]) / 8 > width(&branches[0]).max(MOST_OF_A_STUB) {
                choices.swap(0, 1);
            }
        }
        choices.push(branches);
        all.push(Condition {
            start: starts[at],
            choices,
            several,
            cuts: false,
            key: std::mem::take(&mut keys[at]),
        });
    }
    all
}
