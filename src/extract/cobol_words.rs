//! The words of COBOL sources in fixed and free format: columns, comment and debugging lines,
//! continued words and literals, pseudo text. Every token keeps its physical line.

use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// A word or a number.
    Word,
    /// A literal, also the text behind `PIC`.
    Text,
    Period,
    Sign,
    /// The text between `==` and `==`.
    Pseudo,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token {
    pub(super) kind: Kind,
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) line: u32,
}

/// The text of a source: each byte that is no UTF-8 stands for the sign of Latin-1, so columns
/// keep their width.
pub(super) fn decoded(content: &[u8]) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(content) {
        Ok(text) => text.into(),
        Err(_) => content
            .iter()
            .map(|&byte| char::from(byte))
            .collect::<String>()
            .into(),
    }
}

/// The code of a file as one text without columns and comments, with its tokens.
pub(super) struct Words {
    text: String,
    /// The text in capitals: names and words of COBOL ignore case.
    upper: String,
    pub(super) tokens: Vec<Token>,
}

impl Words {
    pub(super) fn new(source: &str) -> Self {
        let (text, starts) = logical(source);
        let upper = text.to_ascii_uppercase();
        let tokens = lex(&text, &upper, &starts, 0..text.len());
        Self {
            text,
            upper,
            tokens,
        }
    }

    pub(super) fn count(&self) -> usize {
        self.tokens.len()
    }

    /// A word in capitals or a sign; nothing for a literal.
    pub(super) fn up(&self, at: usize) -> &str {
        self.tokens.get(at).map_or("", |token| match token.kind {
            Kind::Text | Kind::Pseudo => "",
            _ => &self.upper[token.start as usize..token.end as usize],
        })
    }

    pub(super) fn text(&self, at: usize) -> &str {
        self.tokens.get(at).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    pub(super) fn is(&self, at: usize, kind: Kind) -> bool {
        self.tokens.get(at).is_some_and(|token| token.kind == kind)
    }

    /// Whether the token is a word that can be a name, not a number.
    pub(super) fn is_name(&self, at: usize) -> bool {
        self.is(at, Kind::Word)
            && self
                .text(at)
                .bytes()
                .any(|byte| byte.is_ascii_alphabetic() || byte >= 0x80)
    }

    pub(super) fn line(&self, at: usize) -> u32 {
        self.tokens
            .get(at.min(self.tokens.len().saturating_sub(1)))
            .map_or(1, |token| token.line)
    }

    /// The text of a literal without its quotes.
    pub(super) fn literal(&self, at: usize) -> Option<String> {
        if !self.is(at, Kind::Text) {
            return None;
        }
        let text = self.text(at);
        let mark = text.find(['"', '\''])?;
        let quote = &text[mark..mark + 1];
        let inner = text[mark + 1..]
            .strip_suffix(quote)
            .unwrap_or(&text[mark + 1..]);
        Some(inner.replace(&quote.repeat(2), quote))
    }

    /// The name that a literal or a word states.
    pub(super) fn stated(&self, at: usize) -> String {
        self.literal(at)
            .unwrap_or_else(|| self.text(at).to_owned())
            .trim()
            .to_owned()
    }

    /// The words between two tokens as one line.
    pub(super) fn written(&self, range: Range<usize>) -> String {
        range
            .map(|at| match self.tokens[at].kind {
                Kind::Pseudo => format!("=={}==", self.text(at)),
                _ => self.text(at).to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The names in a pseudo text, or the name that a word is, with their lines.
    pub(super) fn inner(&self, at: usize) -> Vec<(String, u32)> {
        let Some(token) = self.tokens.get(at) else {
            return Vec::new();
        };
        let range = token.start as usize..token.end as usize;
        lex(&self.text, &self.upper, &[], range)
            .into_iter()
            .filter(|word| word.kind == Kind::Word)
            .map(|word| self.upper[word.start as usize..word.end as usize].to_owned())
            .filter(|name| name.bytes().any(|byte| byte.is_ascii_alphabetic()))
            .map(|name| (name, token.line))
            .collect()
    }

    /// The first period at or behind `at`.
    pub(super) fn period(&self, at: usize) -> usize {
        (at..self.count())
            .find(|&at| self.is(at, Kind::Period))
            .unwrap_or(self.count())
    }
}

/// Lines of a file that say which format it has.
const JUDGED: usize = 2_000;

/// Free format: stated by a directive, else by the column of the first division header or program
/// name, else by what most lines look like.
fn is_free(source: &str) -> bool {
    if let Some(free) = source.lines().take(60).find_map(stated_format) {
        return free;
    }
    let is_header = |code: &str| {
        let head = code.get(..14).unwrap_or(code).to_ascii_uppercase();
        ["IDENTIFICATION", "ID DIVISION", "PROGRAM-ID"]
            .iter()
            .any(|word| head.starts_with(word))
    };
    let (mut fixed, mut free) = (0, 0);
    for line in source.lines().take(JUDGED) {
        let expanded;
        let line = if line.contains('\t') {
            expanded = expand_tabs(line);
            &expanded
        } else {
            line
        };
        let code = line.trim_start();
        if code.is_empty() {
            continue;
        }
        let bytes = line.as_bytes();
        let mark = bytes.get(6).copied().unwrap_or(b' ');
        let area = &bytes[..bytes.len().min(6)];
        if !matches!(mark, b'*' | b'/') {
            if line.is_char_boundary(7) && line.len() > 7 && is_header(line[7..].trim_start()) {
                return false;
            }
            if is_header(code) {
                return line.len() - code.len() < 7;
            }
        }
        // Sequence numbers or a mark of a change: six signs without a blank and one with a digit.
        let numbered =
            area.len() == 6 && !area.contains(&b' ') && area.iter().any(u8::is_ascii_digit);
        let empty = area.iter().all(|byte| *byte == b' ');
        let marked =
            matches!(mark, b'*' | b'/' | b'-' | b'D' | b'd' | b'$') && !code.starts_with("*>");
        if numbered && (marked || mark == b' ') || empty && marked {
            fixed += 1;
        } else if !empty && !code.starts_with("*>") {
            free += 1;
        }
    }
    free > fixed
}

/// `>>SOURCE FORMAT IS FREE`, `$SET SOURCEFORMAT"FIXED"`
fn stated_format(line: &str) -> Option<bool> {
    let at = line.find(">>").or_else(|| line.find('$'))?;
    let upper = line[at..].to_ascii_uppercase();
    let rest = &upper[upper.find("SOURCE")? + 6..];
    match (rest.find("FREE"), rest.find("FIXED")) {
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        _ => None,
    }
}

/// The quote that is open at the end of a line, and the line without its `*>` comment.
fn open_quote(line: &str, from: Option<u8>) -> (Option<u8>, &str) {
    let bytes = line.as_bytes();
    let mut quote = from;
    let mut at = 0;
    while at < bytes.len() {
        match (quote, bytes[at]) {
            (Some(open), byte) if byte == open => {
                if bytes.get(at + 1) == Some(&open) {
                    at += 1;
                } else {
                    quote = None;
                }
            }
            (None, byte @ (b'"' | b'\'')) => quote = Some(byte),
            (None, b'*') if bytes.get(at + 1) == Some(&b'>') => return (None, &line[..at]),
            _ => {}
        }
        at += 1;
    }
    (quote, line)
}

/// The signs in the columns `from..to` of a line.
fn columns(line: &str, from: usize, to: usize) -> &str {
    let place = |column: usize| {
        if line.is_ascii() {
            column.min(line.len())
        } else {
            line.char_indices()
                .nth(column)
                .map_or(line.len(), |(at, _)| at)
        }
    };
    &line[place(from)..place(to).max(place(from))]
}

/// The code of all lines, joined where a line continues the one before, and where each physical
/// line starts in it.
fn logical(source: &str) -> (String, Vec<(u32, u32)>) {
    let mut free = is_free(source);
    let mut code = String::with_capacity(source.len());
    let mut starts: Vec<(u32, u32)> = Vec::new();
    let mut quote: Option<u8> = None;
    // Columns that the line before fills in the code area.
    let mut width = 0;
    for (index, line) in source.lines().enumerate() {
        let number = index as u32 + 1;
        let line = line.trim_end_matches(['\r', '\x1a']);
        let expanded;
        let tabbed = line.contains('\t');
        let line = if tabbed {
            expanded = expand_tabs(line);
            &expanded
        } else {
            line
        };
        if quote.is_none() {
            let directive = line.trim_start();
            if directive.starts_with(">>")
                || directive
                    .get(..4)
                    .is_some_and(|word| word.eq_ignore_ascii_case("$SET"))
                || columns(line, 7, 9) == ">>"
            {
                free = stated_format(line).unwrap_or(free);
                continue;
            }
        }
        let mut continued = false;
        let text = if free {
            line
        } else {
            match line.as_bytes().get(6) {
                Some(b'*' | b'/' | b'D' | b'd' | b'$') => continue,
                Some(b'-') => continued = true,
                _ => {}
            }
            // An editor counts a tab as one character, so the end of the area is unknown.
            columns(line, 7, if tabbed { usize::MAX } else { 72 })
        };
        let text = if continued {
            let rest = text.trim_start();
            if quote.is_some() {
                // The literal before goes to column 72, this one starts behind its quote.
                for _ in width..65 {
                    code.push(' ');
                }
                rest.get(1..).unwrap_or("")
            } else {
                code.truncate(code.trim_end().len());
                rest
            }
        } else {
            quote = None;
            code.push('\n');
            text
        };
        let (still, text) = open_quote(text, quote);
        let text = if still.is_some() {
            text
        } else {
            text.trim_end()
        };
        quote = still;
        width = if continued { 65 } else { text.chars().count() };
        starts.push((code.len() as u32, number));
        code.push_str(text);
    }
    (code, starts)
}

fn expand_tabs(line: &str) -> String {
    let mut expanded = String::with_capacity(line.len() + 16);
    let mut column = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let next = (column / 8 + 1) * 8;
            for _ in column..next {
                expanded.push(' ');
            }
            column = next;
        } else {
            expanded.push(ch);
            column += 1;
        }
    }
    expanded
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte >= 0x80 || matches!(byte, b'-' | b'_' | b'#' | b'@' | b'$')
}

/// The end of a mark that `REPLACING` fills: `:TAG:` or `(TAG)`.
fn mark(bytes: &[u8], at: usize) -> Option<usize> {
    let close = match bytes.get(at)? {
        b':' => b':',
        b'(' => b')',
        _ => return None,
    };
    let inner = bytes[at + 1..]
        .iter()
        .take_while(|byte| is_word(**byte))
        .count();
    let end = at + 1 + inner;
    (inner > 0 && bytes.get(end) == Some(&close)).then_some(end + 1)
}

/// The end of a mark that starts a name: `:TAG:-CODE`, `(NAME)O`.
fn leading_mark(bytes: &[u8], at: usize) -> Option<usize> {
    let end = mark(bytes, at)?;
    let next = *bytes.get(end)?;
    let joined = next == b'-'
        && bytes
            .get(end + 1)
            .is_some_and(|byte| byte.is_ascii_alphabetic());
    let glued = bytes[at] == b'(' && next.is_ascii_alphanumeric();
    let fresh = at == 0 || !is_word(bytes[at - 1]);
    (fresh && (joined || glued)).then_some(end)
}

fn lex(text: &str, upper: &str, starts: &[(u32, u32)], range: Range<usize>) -> Vec<Token> {
    let bytes = text.as_bytes();
    let mut tokens: Vec<Token> = Vec::new();
    let mut row = starts.partition_point(|&(start, _)| start as usize <= range.start);
    let mut at = range.start;
    let mut picture = false;
    // Commas separate nothing in COBOL, tables in SQL.
    let mut sql = false;
    while at < range.end {
        let byte = bytes[at];
        if byte.is_ascii_whitespace() || matches!(byte, b',' | b';') && !sql {
            at += 1;
            continue;
        }
        while starts
            .get(row)
            .is_some_and(|&(start, _)| start as usize <= at)
        {
            row += 1;
        }
        let line = row.checked_sub(1).map_or(1, |row| starts[row].1);
        let start = at;
        let kind;
        if picture {
            // `PIC IS X(5).`: the text up to the next blank.
            while at < range.end && !bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            if upper[start..at] == *"IS" {
                continue;
            }
            picture = false;
            while at > start + 1 && matches!(bytes[at - 1], b'.' | b',' | b';') {
                at -= 1;
            }
            kind = Kind::Text;
        } else if matches!(byte, b'"' | b'\'')
            || bytes
                .get(at + 1)
                .is_some_and(|next| matches!(next, b'"' | b'\''))
                && matches!(
                    byte.to_ascii_uppercase(),
                    b'X' | b'N' | b'Z' | b'B' | b'G' | b'H' | b'U'
                )
        {
            let open = at + usize::from(!matches!(byte, b'"' | b'\''));
            let quote = bytes[open];
            at = open + 1;
            while at < range.end && bytes[at] != b'\n' {
                if bytes[at] == quote {
                    if bytes.get(at + 1) != Some(&quote) {
                        break;
                    }
                    at += 1;
                }
                at += 1;
            }
            at = (at + 1).min(range.end);
            kind = Kind::Text;
        } else if text[at..range.end].starts_with("==") {
            let end = text[at + 2..range.end]
                .find("==")
                .map_or(range.end, |end| at + 2 + end);
            tokens.push(Token {
                kind: Kind::Pseudo,
                start: at as u32 + 2,
                end: end as u32,
                line,
            });
            at = (end + 2).min(range.end);
            continue;
        } else if is_word(byte) && !matches!(byte, b'-' | b'_')
            || leading_mark(bytes, at).is_some_and(|end| end <= range.end)
        {
            at = leading_mark(bytes, at).unwrap_or(at);
            while at < range.end {
                if is_word(bytes[at]) {
                    at += 1;
                } else if bytes[at - 1] == b'-'
                    && let Some(end) = mark(bytes, at).filter(|&end| end <= range.end)
                {
                    // `FLG-(NAME)-OK`
                    at = end;
                } else {
                    break;
                }
            }
            // `3.14`
            let number = bytes[start..at].iter().all(u8::is_ascii_digit);
            if number
                && bytes.get(at) == Some(&b'.')
                && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
            {
                at += 1;
                while at < range.end && bytes[at].is_ascii_alphanumeric() {
                    at += 1;
                }
            }
            while at > start + 1 && bytes[at - 1] == b'-' {
                at -= 1;
            }
            kind = Kind::Word;
            let word = &upper[start..at];
            picture = matches!(word, "PIC" | "PICTURE");
            sql = match word {
                "SQL" => tokens.last().is_some_and(|last| {
                    matches!(
                        &upper[last.start as usize..last.end as usize],
                        "EXEC" | "EXECUTE"
                    )
                }),
                "END-EXEC" => false,
                _ => sql,
            };
        } else if byte == b'.' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit) {
            // `.5`
            at += 1;
            while at < range.end && bytes[at].is_ascii_alphanumeric() {
                at += 1;
            }
            kind = Kind::Word;
        } else {
            at += 1;
            kind = if byte == b'.' {
                Kind::Period
            } else {
                Kind::Sign
            };
        }
        // A cut inside of a character cannot happen: words take every byte of one.
        tokens.push(Token {
            kind,
            start: start as u32,
            end: at as u32,
            line,
        });
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &str) -> Vec<String> {
        let words = Words::new(source);
        (0..words.count())
            .map(|at| format!("{} {}", words.line(at), words.text(at)))
            .collect()
    }

    #[test]
    fn columns_comments_and_continued_lines() {
        assert_eq!(
            read(
                "000100 ID DIVISION.\n000200* no\n000300D    DEBUG\n000400     MOVE 'A B                                                   G\n000500-    'HOST' TO WS-                                                NOTE\n000600-    NAME.\n000700     05 X PIC S9(4)V99.\n"
            ),
            [
                "1 ID",
                "1 DIVISION",
                "1 .",
                "4 MOVE",
                "4 'A B                                                   GHOST'",
                "5 TO",
                "5 WS-NAME",
                "6 .",
                "7 05",
                "7 X",
                "7 PIC",
                "7 S9(4)V99",
                "7 ."
            ]
        );
    }

    #[test]
    fn free_format_and_pseudo_text() {
        assert_eq!(
            read(
                "move :T:-a to x-(T)-b (T)c d(i) e(1:2) :f\nprogram-id. Größe. *> note \"\nmove X\"0D\" to a-b(3.5) \"it\"\"s\"\ncopy a replacing ==:T:== by ==W==.\n"
            ),
            [
                "1 move",
                "1 :T:-a",
                "1 to",
                "1 x-(T)-b",
                "1 (T)c",
                "1 d",
                "1 (",
                "1 i",
                "1 )",
                "1 e",
                "1 (",
                "1 1",
                "1 :",
                "1 2",
                "1 )",
                "1 :",
                "1 f",
                "2 program-id",
                "2 .",
                "2 Größe",
                "2 .",
                "3 move",
                "3 X\"0D\"",
                "3 to",
                "3 a-b",
                "3 (",
                "3 3.5",
                "3 )",
                "3 \"it\"\"s\"",
                "4 copy",
                "4 a",
                "4 replacing",
                "4 :T:",
                "4 by",
                "4 W",
                "4 ."
            ]
        );
    }

    #[test]
    fn cut_sources_end() {
        let text = "000100 ID DIVISION.\n000200     MOVE 'ä\n000300-    'b' TO ==c== PIC X.\n\tDISPLAY \"d\".";
        for end in 0..=text.len() {
            if text.is_char_boundary(end) {
                read(&text[..end]);
                read(&text[end..]);
            }
        }
        read(&"      -'".repeat(20_000));
        read(&"      -'\n".repeat(20_000));
    }

    #[test]
    fn the_format_follows_most_lines() {
        for (source, free) in [
            ("\tIDENTIFICATION DIVISION.\n", false),
            ("SEQ000 IDENTIFICATION DIVISION.\n", false),
            ("  identification division.\n", true),
            (
                "       01  CUST.\nCR1234     05  AGE PIC 9.\n           05  ZIP PIC 9.\n",
                false,
            ),
            (
                "CR1234     MOVE 1 TO A.\n      * PERFORM GHOST\n      *    PERFORM GHOST.\n",
                false,
            ),
            ("*> note\n01 ROW.\n    02 ID PIC 9.\n", true),
            ("SELECT ROWS ASSIGN TO X.\n", true),
        ] {
            assert_eq!(is_free(source), free, "{source}");
        }
        let latin: Vec<u8> = b"           DISPLAY 'Pr\xfcfung ' .".to_vec();
        assert_eq!(decoded(&latin).chars().count(), latin.len());
        let wide = format!("           DISPLAY '{}'.\n       NEXT-1.\n", "ä".repeat(50));
        assert_eq!(read(&wide)[2..], ["1 .", "2 NEXT-1", "2 ."]);
    }
}
