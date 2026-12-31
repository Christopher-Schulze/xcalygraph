//! Under which condition a line of a function runs, read from its source when somebody asks:
//! `if !ready`, `case "stop"`, `defer`, `catch IOException e`. Nothing of it is stored.

use super::fast::lexer::Lexer;
use super::paired::Paired;
use crate::domain::filetype::FileType;
use std::ops::Range;

/// Conditions named for one site, the innermost ones.
const SHOWN: usize = 2;
/// Words that leave a block.
const EXITS: [&str; 9] = [
    "return", "throw", "continue", "break", "panic", "goto", "exit", "raise", "die",
];
/// What stands in front of the errors that a caller handles itself.
const CAUGHT: &str = "caught";
/// Longest condition that is shown.
const WIDTH: usize = 56;

/// The conditions around the word `name` on a line, outermost first; empty if it always runs.
/// `body` are the lines of the function around it.
pub fn guards(
    file_type: FileType,
    source: &str,
    body: Range<u32>,
    line: u32,
    name: &str,
) -> Vec<String> {
    // Only the function around is read, whatever stands beside it in the file.
    let mut ends = memchr::memchr_iter(b'\n', source.as_bytes()).map(|at| at + 1);
    let start = match body.start as usize {
        0 | 1 => 0,
        first => ends.nth(first - 2).unwrap_or(source.len()),
    };
    let lines = body.end.saturating_sub(body.start) as usize;
    let end = ends.nth(lines).unwrap_or(source.len());
    let source = &source[start..end];
    let line = line.saturating_sub(body.start.max(1)) + 1;
    let body = 1..lines as u32 + 1;
    let mut found = match file_type {
        FileType::Python
        | FileType::Ruby
        | FileType::Lua
        | FileType::Bash
        | FileType::Elixir
        | FileType::Julia => indented(file_type, source, body, line, name),
        _ => match lexer(file_type, source.as_bytes()) {
            Some(lexer) => braced(file_type, source, lexer, body, line, name),
            None => Vec::new(),
        },
    };
    // `while true` says nothing about when.
    found.retain(|guard| {
        !matches!(
            guard.to_lowercase().as_str(),
            "while true" | "while 1" | "else"
        )
    });
    // The nearest handler of what the call throws; it stands behind the conditions.
    let caught = found.iter().rposition(|guard| guard.starts_with(CAUGHT));
    let caught = caught.map(|at| found[at].clone());
    found.retain(|guard| !guard.starts_with(CAUGHT));
    let hidden = found.len().saturating_sub(SHOWN);
    found.drain(..hidden);
    found.extend(caught);
    found
}

pub(super) fn lexer(file_type: FileType, source: &[u8]) -> Option<Lexer<'_>> {
    Some(match file_type {
        FileType::Go
        | FileType::Java
        | FileType::Scala
        | FileType::Php
        | FileType::Groovy
        | FileType::Zig => Lexer::new(source),
        #[cfg(feature = "lang-csharp")]
        FileType::CSharp => Lexer::new_cs(source),
        FileType::Dart => Lexer::new_dart(source),
        #[cfg(feature = "lang-rust")]
        FileType::Rust => Lexer::new_rs(source),
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        FileType::TypeScript | FileType::JavaScript => Lexer::new_ts(source),
        #[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
        FileType::C | FileType::Cpp | FileType::ObjC => Lexer::new_c(source),
        #[cfg(feature = "lang-kotlin")]
        FileType::Kotlin => Lexer::new_kt(source),
        #[cfg(feature = "lang-swift")]
        FileType::Swift => Lexer::new_sw(source),
        _ => return None,
    })
}

/// Direct block boundaries for a cited keyword, preserving source offsets.
pub struct Finalizer<'a> {
    pub byte: usize,
    pub entry: u32,
    pub cleanup: u32,
    pub line: u32,
    pub action: &'a str,
}

pub fn token_finalizers(language: FileType, source: &str, line: u32) -> Vec<Finalizer<'_>> {
    let tokens = match language {
        #[cfg(feature = "lang-vbnet")]
        FileType::VbNet => return super::fast::vbnet::finalizers(source, line),
        // Groovy's grammar loses entire methods on optional semicolons.
        FileType::Groovy => Paired::new(source, Lexer::groovy_blocks(source.as_bytes())),
        FileType::Apex if !source.contains("'''") => {
            Paired::new(source, Lexer::new(source.as_bytes()))
        }
        _ => return Vec::new(),
    };
    let keyword = |at, word| {
        let text = tokens.at(at);
        text == word || (language == FileType::Apex && text.eq_ignore_ascii_case(word))
    };
    let mut found = Vec::new();
    if tokens.tokens.iter().enumerate().any(|(i, t)| {
        let partner = tokens.partner[i] as usize;
        t.bad
            || match tokens.at(i) {
                "{" => tokens.at(partner) != "}",
                "[" => tokens.at(partner) != "]",
                "(" => tokens.at(partner) != ")",
                "}" | ")" | "]" => partner == i,
                _ => false,
            }
    }) {
        return found;
    }
    let after = |at, open| (tokens.at(at) == open).then(|| tokens.behind(at));
    for start in 0..tokens.count() {
        if !keyword(start, "try") || tokens.before(start, 1) == "." {
            continue;
        }
        let Some(mut end) = after(start + 1, "{") else {
            continue;
        };
        while keyword(end, "catch") {
            let Some(next) = after(end + 1, "(").and_then(|i| after(i, "{")) else {
                break;
            };
            end = next;
        }
        if !keyword(end, "finally") || (tokens.line(start) != line && tokens.line(end) != line) {
            continue;
        }
        let Some(stop) = after(end + 1, "{") else {
            continue;
        };
        let first = end + 2;
        if first < stop - 1 {
            found.push(Finalizer {
                byte: tokens.start(if tokens.line(start) == line {
                    start
                } else {
                    end
                }),
                entry: tokens.line(start),
                cleanup: tokens.line(end),
                line: tokens.line(first),
                action: source[tokens.start(first)..tokens.start(stop - 1)].trim_end(),
            });
        }
    }
    found
}

struct Reader<'t> {
    words: Paired<'t>,
    file_type: FileType,
}

fn braced(
    file_type: FileType,
    source: &str,
    lexer: Lexer<'_>,
    body: Range<u32>,
    line: u32,
    name: &str,
) -> Vec<String> {
    let reader = Reader {
        words: Paired::new(source, lexer),
        file_type,
    };
    let words = &reader.words;
    let on_line = || (0..words.count()).filter(|&at| words.line(at) == line);
    let Some(site) = on_line()
        .find(|&at| words.at(at) == name)
        .or_else(|| on_line().next())
    else {
        return Vec::new();
    };
    let start = (0..words.count())
        .find(|&at| words.line(at) >= body.start)
        .unwrap_or(0);
    let mut found = Vec::new();
    let mut at = site;
    // From the site outwards, one bracket after the other.
    loop {
        let opened = reader.around(at, start);
        let from = opened.map_or(start, |open| open + 1);
        found.extend(reader.in_front(at, from));
        found.extend(reader.tried_before(at, from, start));
        found.extend(reader.exits(from, at));
        let Some(open) = opened else { break };
        if words.at(open) == "{" {
            found.extend(reader.block(open, start));
        }
        at = open;
    }
    found.reverse();
    found
}

impl Reader<'_> {
    /// The bracket that encloses a token.
    fn around(&self, at: usize, start: usize) -> Option<usize> {
        let words = &self.words;
        (start..at)
            .rev()
            .find(|&open| words.opens(open) && words.behind(open) > at)
    }

    fn starts_statement(&self, at: usize) -> bool {
        at == 0 || matches!(self.words.at(at - 1), ";" | "{" | "}") || {
            let ends_lines = matches!(
                self.file_type,
                FileType::Go
                    | FileType::Kotlin
                    | FileType::Swift
                    | FileType::Scala
                    | FileType::Groovy
                    | FileType::JavaScript
                    | FileType::TypeScript
            );
            // A line that an operator starts or ends goes on.
            let goes_on = |word: &str| {
                word.starts_with([
                    '?', ':', '.', '&', '|', '+', '-', '*', '/', '=', ',', '(', '[', '<',
                ])
            };
            ends_lines
                && self.words.line(at - 1) < self.words.line(at)
                && !goes_on(self.words.at(at - 1))
                && !(goes_on(self.words.at(at)) && !self.words.at(at).starts_with(['(', '[', '<']))
        }
    }

    fn is_word(&self, at: usize, words: &[&str]) -> bool {
        self.words.is_word(at) && words.contains(&self.words.at(at))
    }

    /// What the statement around a token states in front of it: `if (x) call()`, `case 1: call()`,
    /// `ready && call()`, `defer call()`. `from` is the first token of its block.
    fn in_front(&self, at: usize, from: usize) -> Vec<String> {
        let words = &self.words;
        let mut found = Vec::new();
        let mut before = at;
        let mut arm = None;
        // Branches behind the site whose `?` still follows.
        let mut colons = 0_usize;
        // Behind a comma another argument or field starts.
        let mut separated = false;
        while before > from {
            before -= 1;
            // A bracket that closes in front of the token is passed as a whole.
            if matches!(words.at(before), ")" | "]" | "}") {
                let close = before;
                let open = (from..close)
                    .rev()
                    .find(|&open| words.opens(open) && words.behind(open) == close + 1);
                let Some(open) = open else { break };
                before = open;
                // `if (ready) call()` without braces
                let head = open.checked_sub(1).filter(|&head| head >= from);
                if words.at(close + 1) != "{"
                    && let Some(head) = head
                    && arm.is_none()
                    && self.same_statement(close, at)
                {
                    if self.is_word(head, &["if"]) {
                        let negated = self.words.before(head, 1) == "else";
                        let text = self.text(open + 1..close);
                        found.push(if negated {
                            format!("else if {text}")
                        } else {
                            format!("if {text}")
                        });
                    } else if self.is_word(head, &["while"]) {
                        found.push(format!("while {}", self.text(open + 1..close)));
                    }
                }
                continue;
            }
            let word = words.at(before);
            if self.is_word(before, &["defer", "errdefer", "go"])
                && matches!(
                    self.file_type,
                    FileType::Go | FileType::Zig | FileType::Swift
                )
                && self.same_statement(before, at)
            {
                found.push(word.to_owned());
            }
            // `ready && call()`; the lexer gives the sign as two tokens.
            let both = word == "&" && words.before(before, 1) == "&";
            if both && !separated && self.same_statement(before, at) {
                if let Some(left) = self.operand(from, before - 1) {
                    found.push(format!("if {}", self.text(left..before - 1)));
                }
                before -= 1;
                continue;
            }
            // `ready ? call() : wait()`
            separated |= word == ",";
            if self.has_ternary() && !separated && self.same_statement(before, at) {
                if word == ":" {
                    colons += 1;
                } else if word == "?"
                    && (colons > 0 || self.has_other(at))
                    && !words.at(before + 1).starts_with(['.', '?', ':', ')', ','])
                    && words.before(before, 1) != "?"
                {
                    // A whole `a ? b : c` stands between: the other one is meant.
                    if colons < 2
                        && let Some(left) = self.operand(from, before)
                    {
                        let text = self.text(left..before);
                        found.push(match colons {
                            0 => format!("if {text}"),
                            _ => format!("else of {text}"),
                        });
                    }
                    colons = colons.saturating_sub(1);
                }
            }
            // `case "stop":` of the arm around the token
            if arm.is_none() && self.is_word(before, &["case", "default"]) && self.is_label(before)
            {
                arm = Some(before);
                // Behind the pattern, not inside of its brackets: `case src[i:]:`.
                let mut end = before;
                while end < at
                    && !matches!(words.at(end), ":" | "=>" | "->")
                    && !(words.at(end) == "=" && words.at(end + 1) == ">")
                {
                    end = if words.opens(end) {
                        words.behind(end)
                    } else {
                        end + 1
                    };
                }
                let colon = (end < at).then_some(end);
                if let Some(colon) = colon {
                    found.push(match word {
                        "default" => "default".to_owned(),
                        _ => format!("case {}", self.text(before + 1..colon)),
                    });
                }
            }
        }
        found
    }

    /// `if (!ready) return;` in front of a token in its block: what follows runs unless it holds.
    /// The nearest one; a passed error (`err != nil`) is the usual way on, no condition.
    fn exits(&self, from: usize, at: usize) -> Option<String> {
        let words = &self.words;
        let mut found = None;
        let mut next = from;
        while next < at {
            // Each arm of a selection starts anew.
            if self.is_word(next, &["case", "default"]) && self.is_label(next) {
                found = None;
            }
            let guard = self.is_word(next, &["guard"]) && self.file_type == FileType::Swift;
            if !(guard || self.is_word(next, &["if"])) || words.before(next, 1) == "else" {
                next = if words.opens(next) {
                    words.behind(next)
                } else {
                    next + 1
                };
                continue;
            }
            // The condition ends at the block or, without one, behind its brackets.
            let bracketed = words.at(next + 1) == "(";
            let mut end = next + 1;
            if bracketed {
                end = words.behind(end);
            }
            if !(bracketed && words.at(end) != "{" && !words.at(end).starts_with(['&', '|'])) {
                while end < at && words.at(end) != "{" && words.at(end) != ";" {
                    end = if words.opens(end) {
                        words.behind(end)
                    } else {
                        end + 1
                    };
                }
            }
            let condition = next + 1..end - usize::from(guard && words.before(end, 1) == "else");
            let (body, behind) = match words.at(end) {
                "{" => (end + 1..words.behind(end) - 1, words.behind(end)),
                _ => {
                    let stop = (end..at).find(|&at| words.at(at) == ";").unwrap_or(at);
                    (end..stop, stop + 1)
                }
            };
            if behind > at {
                break;
            }
            next = behind.max(next + 1);
            // A statement of the block itself leaves it, none behind another condition.
            let mut inner = body.start;
            let mut leaves = false;
            while inner < body.end && !leaves {
                let alone = !matches!(words.before(inner, 1), ")" | "else");
                let first = inner == body.start || self.starts_statement(inner);
                leaves = self.is_word(inner, &EXITS) && first && alone;
                inner = if words.opens(inner) {
                    words.behind(inner)
                } else {
                    inner + 1
                };
            }
            if !leaves || !guard && words.at(behind) == "else" {
                continue;
            }
            let text = self.text(condition);
            if says_when(&text) {
                found = Some(format!("{} {text}", if guard { "if" } else { "unless" }));
            }
        }
        found
    }

    /// The first token of the operand that ends in front of a sign.
    fn operand(&self, from: usize, sign: usize) -> Option<usize> {
        let words = &self.words;
        let mut start = None;
        let mut at = sign;
        while at > from {
            at -= 1;
            if matches!(words.at(at), ")" | "]" | "}") {
                let open = (from..at)
                    .rev()
                    .find(|&open| words.opens(open) && words.behind(open) == at + 1)?;
                at = open;
            } else if self.ends_operand(at) {
                break;
            }
            start = Some(at);
            if self.starts_statement(at) {
                break;
            }
        }
        start
    }

    /// Whether a `:` of the same statement follows: `?` of `object?` has none.
    fn has_other(&self, at: usize) -> bool {
        let words = &self.words;
        let mut next = at;
        while next < words.count() {
            match words.at(next) {
                ":" => return true,
                ";" | ")" | "]" | "}" | "," => return false,
                _ => {
                    next = if words.opens(next) {
                        words.behind(next)
                    } else {
                        next + 1
                    }
                }
            }
        }
        false
    }

    fn has_ternary(&self) -> bool {
        !matches!(
            self.file_type,
            FileType::Go | FileType::Rust | FileType::Kotlin | FileType::Scala | FileType::Zig
        )
    }

    fn ends_operand(&self, at: usize) -> bool {
        // `=` alone assigns, `==` compares.
        let touches = |one: usize, two: usize| {
            let tokens = &self.words.tokens;
            tokens
                .get(two)
                .is_some_and(|two| tokens[one].end == two.start)
        };
        let behind =
            at > 0 && touches(at - 1, at) && self.words.at(at - 1).ends_with(['=', '!', '<', '>']);
        let before = touches(at, at + 1) && self.words.at(at + 1).starts_with('=');
        // `||`, `&&`
        let word = self.words.at(at);
        if matches!(word, "|" | "&")
            && (self.words.before(at, 1) == word || self.words.at(at + 1) == word)
        {
            return true;
        }
        // `=>` in two tokens
        if self.words.at(at) == ">" && at > 0 && touches(at - 1, at) && self.words.at(at - 1) == "="
        {
            return true;
        }
        if self.words.at(at) == "=" && (behind || before) {
            return false;
        }
        matches!(
            self.words.at(at),
            ";" | "{"
                | "}"
                | "("
                | ","
                | "="
                | ":="
                | "||"
                | "return"
                | "default"
                | "if"
                | "case"
                | "while"
                | "for"
                | "switch"
                | "else"
                | "await"
                | "throw"
                | "yield"
                | "?"
                | ":"
                | "=>"
                | "&&"
        )
    }

    /// Whether no statement ends between two tokens.
    fn same_statement(&self, from: usize, at: usize) -> bool {
        if at > from + 1 && self.starts_statement(at) {
            return false;
        }
        let mut next = from + 1;
        while next < at {
            if self.words.opens(next) && self.words.behind(next) <= at {
                next = self.words.behind(next);
                continue;
            }
            if self.words.at(next) == ";" || next > from + 1 && self.starts_statement(next) {
                return false;
            }
            next += 1;
        }
        true
    }

    /// `case` of a selection, no name of the source.
    fn is_label(&self, at: usize) -> bool {
        at == 0
            || matches!(self.words.at(at - 1), ";" | "{" | "}" | ":" | "," | ")")
            || self.words.line(at - 1) < self.words.line(at)
    }

    /// What the block that opens at a brace runs under.
    fn block(&self, open: usize, start: usize) -> Option<String> {
        let words = &self.words;
        // The head: from the end of the statement before to the brace.
        let mut head = open;
        while head > start {
            let before = head - 1;
            if matches!(words.at(before), ")" | "]") {
                let inner = (start..before)
                    .rev()
                    .find(|&inner| words.opens(inner) && words.behind(inner) == before + 1)?;
                head = inner;
                continue;
            }
            // `if value, ok := read(); ok {` of Go
            let header = words.at(before) == ";"
                && self.file_type == FileType::Go
                && words.line(before) == words.line(open);
            // `call(Options{ .. })` opens a value.
            if !header && matches!(words.at(before), ";" | "{" | "}" | "(" | "[") {
                break;
            }
            head = before;
            if self.is_word(
                head,
                &[
                    "if", "for", "while", "switch", "match", "catch", "finally", "try", "do",
                    "else", "defer", "foreach", "guard", "loop",
                ],
            ) || words.at(head) == "->"
                || words.at(head) == "=>"
                || words.at(head) == ">" && words.before(head, 1) == "="
            {
                break;
            }
        }
        let word = words.at(head);
        match word {
            "if" => {
                let text = self.condition(head, open);
                Some(match words.before(head, 1) {
                    "else" => format!("else if {text}"),
                    _ => format!("if {text}"),
                })
            }
            "while" => Some(format!("while {}", self.condition(head, open))),
            "catch" => Some(
                format!("catch {}", self.condition(head, open))
                    .trim_end()
                    .to_owned(),
            ),
            "finally" | "defer" => Some(word.to_owned()),
            "try" | "do" => self.handler(open),
            // `guard ready else { .. }` of Swift, `} else {`
            "else" => Some(self.otherwise(head, start)),
            // `Some(x) => { .. }` of a match
            "=>" | "->" | ">" => {
                let sign = if word == ">" { head - 1 } else { head };
                let selects = matches!(
                    self.file_type,
                    FileType::Rust
                        | FileType::Scala
                        | FileType::Kotlin
                        | FileType::Zig
                        | FileType::Java
                        | FileType::Swift
                );
                let first = (start..sign)
                    .rev()
                    .take_while(|&at| !matches!(words.at(at), "{" | "}" | ";" | ","))
                    .last()?;
                let arms = self
                    .around(first, start)
                    .filter(|&outer| words.at(outer) == "{" && self.is_selection(outer, start));
                let first = first + usize::from(words.at(first) == "case");
                (selects && arms.is_some()).then(|| format!("case {}", self.text(first..sign)))
            }
            _ => None,
        }
    }

    /// `try { .. } catch (IOException e) { .. }`: what the block at a brace has caught.
    fn handler(&self, open: usize) -> Option<String> {
        let words = &self.words;
        let mut next = words.behind(open);
        let mut errors: Vec<String> = Vec::new();
        let (mut handles, mut passes) = (false, true);
        // `on ArgumentError catch (error)` of Dart
        while self.is_word(next, &["catch", "on"]) {
            handles = true;
            let body = (next..words.count()).find(|&at| words.at(at) == "{")?;
            let written = self.text(next + 1..body);
            let written = written.split(" catch").next().unwrap_or("");
            // Without its name: `IOException e`; a script names no type.
            let kind = match self.file_type {
                FileType::JavaScript | FileType::TypeScript => "",
                FileType::Kotlin => written.split(':').next_back().unwrap_or("").trim(),
                FileType::Dart | FileType::Swift => written.trim_start_matches("let ").trim(),
                _ => written.rsplit_once(' ').map_or(written, |(kind, _)| kind),
            };
            if !kind.is_empty() {
                errors.push(kind.to_owned());
            }
            next = words.behind(body);
            let last = (body + 1..next.saturating_sub(1))
                .rev()
                .find(|&at| self.is_word(at, &["throw", "rethrow"]) && self.starts_statement(at));
            let end = next - 1 - usize::from(words.before(next - 1, 1) == ";");
            passes &= last.is_some_and(|last| last + 1 >= end || self.same_statement(last, end));
        }
        handles.then(|| caught(&errors, passes))
    }

    /// The condition behind a word: the brackets where a language needs them.
    fn condition(&self, head: usize, end: usize) -> String {
        let bare = matches!(
            self.file_type,
            FileType::Go | FileType::Rust | FileType::Swift | FileType::Zig
        );
        let bracketed = !bare && self.words.at(head + 1) == "(";
        self.text(
            head + 1..if bracketed {
                self.words.behind(head + 1)
            } else {
                end
            },
        )
    }

    /// `match x {`, `switch (x) {`, `when (x) {`
    fn is_selection(&self, open: usize, start: usize) -> bool {
        let words = &self.words;
        (start..open)
            .rev()
            .take_while(|&at| !matches!(words.at(at), ";" | "{" | "}"))
            .any(|at| self.is_word(at, &["match", "switch", "when"]))
    }

    /// The condition whose other branch an `else` opens.
    /// The site stands in the condition of an `else if`: the branch before it did not hold.
    fn tried_before(&self, at: usize, from: usize, start: usize) -> Option<String> {
        let words = &self.words;
        let mut head = at;
        // `{`: the site stands in the branch, not in its condition.
        if words.at(at) == "{" {
            return None;
        }
        while head > from {
            head -= 1;
            if matches!(words.at(head), ")" | "]") {
                head = (from..head)
                    .rev()
                    .find(|&open| words.opens(open) && words.behind(open) == head + 1)?;
                continue;
            }
            if matches!(words.at(head), ";" | "{" | "}") {
                return None;
            }
            if self.is_word(head, &["if"]) {
                // `else if (a) call()` runs behind the condition, not in it.
                let inside = words.at(head + 1) != "(" || head + 1 == at;
                let other = head.checked_sub(1).filter(|&it| words.at(it) == "else");
                return other
                    .filter(|_| inside)
                    .map(|other| self.otherwise(other, start));
            }
        }
        None
    }

    fn otherwise(&self, at: usize, start: usize) -> String {
        let words = &self.words;
        let close = at.checked_sub(1).filter(|&close| words.at(close) == "}");
        let open = close.and_then(|close| {
            (start..close)
                .rev()
                .find(|&open| words.opens(open) && words.behind(open) == close + 1)
        });
        let head = match open {
            Some(open) => self.block(open, start),
            // `guard ready else {`
            None => (start..at)
                .rev()
                .take_while(|&at| !matches!(words.at(at), ";" | "{" | "}"))
                .find(|&at| self.is_word(at, &["guard", "if"]))
                .map(|head| format!("if {}", self.condition(head, at))),
        };
        head.map_or("else".to_owned(), |head| {
            let head = head.strip_prefix("else ").unwrap_or(&head);
            format!("else of {}", head.strip_prefix("if ").unwrap_or(head))
        })
    }

    /// The source of a range of tokens on one line, without the brackets around all of it.
    fn text(&self, range: Range<usize>) -> String {
        let words = &self.words;
        let mut range = range;
        while words.at(range.start) == "("
            && words.behind(range.start) == range.end
            && range.len() > 2
        {
            range = range.start + 1..range.end - 1;
        }
        if range.is_empty() {
            return String::new();
        }
        let end = words.tokens[range.end - 1].end as usize;
        clipped(&words.text[words.start(range.start)..end])
    }
}

/// One line of at most `WIDTH` characters without a comment behind it.
fn clipped(text: &str) -> String {
    let text = text.split_once(" # ").map_or(text, |(text, _)| text);
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if line.chars().count() > WIDTH {
        line = line.chars().take(WIDTH - 1).collect();
        line.push('…');
    }
    line
}

/// `caught IOException`; a handler that throws at its end passes the error on.
fn caught(errors: &[String], passes: bool) -> String {
    let errors = clipped(&errors.join(" | "));
    let said = format!("{CAUGHT} {errors}");
    match passes {
        true => format!("{}, rethrown", said.trim_end()),
        false => said.trim_end().to_owned(),
    }
}

/// Whether an exit in front tells something: neither a passed error nor a missing value.
fn says_when(condition: &str) -> bool {
    let missing = ["nil", "null", "None", "nullptr", "NULL", "undefined"];
    let mut words = condition.split_whitespace();
    let (first, sign, last) = (words.next(), words.next(), words.next());
    let single = matches!(sign, Some("==" | "===" | "!=" | "!==" | "is"));
    let absent =
        single && last.is_some_and(|last| missing.contains(&last)) && words.next().is_none();
    let lone = sign.is_none() || first == Some("not") && last.is_none();
    let bare = condition.trim_start_matches("not ").trim_start_matches('!');
    let short = lone && bare.chars().all(|ch| ch.is_alphanumeric() || ch == '_') && bare.len() < 4;
    !condition.is_empty() && !absent && !short
}

/// The head of a block in a language that marks it by words or by its indentation.
enum Head {
    If(String),
    Unless(String),
    ElseIf(String),
    Else,
    While(String),
    Case(String),
    Catch(String),
    Finally,
    Try,
    Function,
}

/// What a line opens; none for a plain statement.
/// A line without the comment behind its code.
fn code_of(file_type: FileType, text: &str) -> &str {
    let sign = if file_type == FileType::Lua {
        "--"
    } else {
        "#"
    };
    let mut quote = None;
    let mut before = b' ';
    for (at, byte) in text.bytes().enumerate() {
        match quote {
            Some(open) if byte == open && before != b'\\' => quote = None,
            Some(_) => {}
            None if matches!(byte, b'"' | b'\'') => quote = Some(byte),
            // `${#name}` and `$#` of a shell are no comments.
            None if before.is_ascii_whitespace() && text[at..].starts_with(sign) => {
                return text[..at].trim_end();
            }
            None => {}
        }
        before = byte;
    }
    text
}

fn head(file_type: FileType, text: &str) -> Option<Head> {
    let text = code_of(file_type, text);
    let word = text
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .next()
        .unwrap_or("");
    let rest = text[word.len()..].trim();
    let ends = |ending: &str| rest.strip_suffix(ending).map(|it| it.trim().to_owned());
    match file_type {
        FileType::Python => {
            let text = text.strip_suffix(':')?;
            let rest = text[word.len().min(text.len())..].trim();
            // Brackets that only join the lines of a condition.
            let joined = rest.strip_prefix("( ").and_then(|it| it.strip_suffix(" )"));
            let rest = joined.unwrap_or(rest).to_owned();
            Some(match word {
                "if" => Head::If(rest),
                "elif" => Head::ElseIf(rest),
                "else" => Head::Else,
                "while" => Head::While(rest),
                "case" => Head::Case(rest),
                "except" => Head::Catch(rest),
                "finally" => Head::Finally,
                "try" => Head::Try,
                "def" | "class" => Head::Function,
                _ => return None,
            })
        }
        FileType::Bash => {
            let ends = |ending: &str| {
                let rest = rest
                    .split_once(&format!("; {ending}"))
                    .map_or(rest, |(rest, _)| rest);
                rest.trim_end_matches(';').trim().to_owned()
            };
            match word {
                "if" => Some(Head::If(ends("then"))),
                "elif" => Some(Head::ElseIf(ends("then"))),
                "else" => Some(Head::Else),
                "while" => Some(Head::While(ends("do"))),
                _ if text.ends_with(')') && !text.contains("$(") && !text.contains("()") => {
                    Some(Head::Case(text.trim_end_matches(')').trim().to_owned()))
                }
                _ if text.ends_with("() {") || word == "function" => Some(Head::Function),
                _ => None,
            }
        }
        FileType::Lua => match word {
            "if" => ends("then").map(Head::If),
            "elseif" => ends("then").map(Head::ElseIf),
            "else" => Some(Head::Else),
            "while" => ends("do").map(Head::While),
            _ => None,
        },
        FileType::Elixir => match word {
            "if" => ends("do").map(Head::If),
            "unless" => ends("do").map(Head::Unless),
            "else" => Some(Head::Else),
            "rescue" | "catch" => Some(Head::Catch(String::new())),
            "after" => Some(Head::Finally),
            "def" | "defp" | "defmacro" => Some(Head::Function),
            _ => text
                .strip_suffix("->")
                .filter(|it| !it.split([' ', '(']).any(|word| word == "fn"))
                .map(|it| Head::Case(it.trim().to_owned())),
        },
        // Ruby and Julia
        _ => Some(match word {
            "if" => Head::If(rest.trim_end_matches(" then").to_owned()),
            "unless" => Head::Unless(rest.to_owned()),
            "elsif" | "elseif" => Head::ElseIf(rest.to_owned()),
            "else" => Head::Else,
            "while" => Head::While(rest.to_owned()),
            "when" => Head::Case(rest.to_owned()),
            "rescue" | "catch" => Head::Catch(rest.to_owned()),
            "ensure" | "finally" => Head::Finally,
            "begin" | "try" => Head::Try,
            "def" | "function" => Head::Function,
            _ => return None,
        }),
    }
}

/// The heads above a line with a smaller indentation, and the exits in front of it.
fn indented(
    file_type: FileType,
    source: &str,
    body: Range<u32>,
    line: u32,
    name: &str,
) -> Vec<String> {
    let lines: Vec<&str> = source.lines().collect();
    let width = |text: &str| text.len() - text.trim_start().len();
    let comment = |text: &str| {
        let text = text.trim_start();
        text.is_empty()
            || text.starts_with('#')
            || file_type == FileType::Lua && text.starts_with("--")
    };
    let Some(own) = lines.get(line as usize - 1) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    // `render if ready` of Ruby
    if file_type == FileType::Ruby && head(file_type, own.trim()).is_none() {
        for (word, said) in [(" if ", "if"), (" unless ", "unless")] {
            if let Some((before, condition)) = own.split_once(word)
                && before.matches(['"', '\'']).count() % 2 == 0
                && before.contains(name)
            {
                found.push(format!("{said} {}", clipped(condition)));
            }
        }
    }
    let mut depth = width(own);
    // The branch in front of the one at a line: a later one is only tried if it did not hold.
    let before = |at: usize, depth: usize| {
        let other = lines[..at].iter().rev();
        let other = other
            .clone()
            .find(|it| !comment(it) && width(it) <= depth)
            .and_then(|it| head(file_type, it.trim()));
        match other {
            Some(Head::If(condition) | Head::ElseIf(condition)) => {
                Some(format!("else of {}", clipped(&condition)))
            }
            _ => None,
        }
    };
    let tried = matches!(head(file_type, own.trim()), Some(Head::ElseIf(_)));
    if tried {
        found.extend(before(line as usize - 1, depth));
    }
    // Levels whose nearest exit is named.
    let mut named: Vec<usize> = Vec::new();
    let mut above = line as usize - 1;
    while above > body.start as usize && depth > 0 {
        above -= 1;
        let text = lines[above];
        if comment(text) || width(text) > depth {
            continue;
        }
        let opened = head(file_type, text.trim());
        if width(text) == depth {
            // `if not ready:` with an exit as its last line, at the level of the site
            let (Some(Head::If(condition)), false) = (opened, named.contains(&depth)) else {
                continue;
            };
            let inside = &lines[above + 1..line as usize - 1];
            let end = inside
                .iter()
                .position(|it| !comment(it) && width(it) <= depth);
            let end = end.unwrap_or(inside.len());
            let last = inside[..end].iter().rev().find(|it| !comment(it));
            let leaves = last.is_some_and(|last| {
                EXITS.contains(&last.trim().split([' ', '(']).next().unwrap_or(""))
            });
            let other = inside.get(end).and_then(|it| head(file_type, it.trim()));
            // The site itself can be the next branch.
            let next = end == inside.len() && tried;
            let other = next || matches!(other, Some(Head::Else | Head::ElseIf(_)));
            if leaves && !other && says_when(&condition) {
                named.push(depth);
                found.push(format!("unless {}", clipped(&condition)));
            }
            continue;
        }
        depth = width(text);
        // `):` ends a head over several lines, which starts at the same level.
        let opened = match opened {
            None if text.trim().starts_with([')', ']', '}']) => {
                let start = (body.start as usize - 1..above)
                    .rev()
                    .find(|&start| !comment(lines[start]) && width(lines[start]) <= depth);
                let whole = start.map(|start| {
                    above = start;
                    lines[start..]
                        .iter()
                        .take_while(|it| !std::ptr::eq(**it, text))
                        .map(|it| it.trim())
                        .chain([text.trim()])
                        .collect::<Vec<_>>()
                        .join(" ")
                });
                whole.and_then(|whole| head(file_type, &whole))
            }
            opened => opened,
        };
        let Some(opened) = opened else {
            continue;
        };
        match opened {
            Head::If(condition) => found.push(format!("if {}", clipped(&condition))),
            Head::Unless(condition) => found.push(format!("unless {}", clipped(&condition))),
            Head::ElseIf(condition) => found.push(format!("else if {}", clipped(&condition))),
            Head::While(condition) => found.push(format!("while {}", clipped(&condition))),
            Head::Case(pattern) => found.push(format!("case {}", clipped(&pattern))),
            Head::Catch(error) => {
                found.push(format!("catch {}", clipped(&error)).trim_end().to_owned())
            }
            Head::Finally => found.push("finally".to_owned()),
            Head::Try => {
                let mut errors: Vec<String> = Vec::new();
                let (mut handles, mut passes) = (false, true);
                let mut last = "";
                for text in lines[line as usize..].iter().filter(|it| !comment(it)) {
                    if width(text) > depth {
                        last = text.trim();
                        continue;
                    }
                    passes &= !handles || last.starts_with("raise");
                    let clause = head(file_type, text.trim()).filter(|_| width(text) == depth);
                    let Some(Head::Catch(error)) = clause else {
                        break;
                    };
                    handles = true;
                    let error = error.split(" as ").next().unwrap_or("");
                    let error = error.split("=>").next().unwrap_or("").trim();
                    if !error.is_empty() {
                        errors.push(error.to_owned());
                    }
                }
                if handles {
                    found.push(caught(&errors, passes));
                }
            }
            Head::Else => found.extend(before(above, depth)),
            Head::Function => break,
        }
    }
    // The first line of a condition over several lines is none.
    let open = |guard: &String| {
        ["||", "&&", " and", " or"]
            .iter()
            .any(|end| guard.ends_with(end))
    };
    found.retain(|guard| !open(guard));
    found.reverse();
    found
}

#[cfg(all(test, feature = "lang-go", feature = "lang-typescript"))]
mod tests {
    use super::guards;
    use crate::domain::filetype::FileType;

    /// The conditions of the line with `call(` in a source that starts with its function.
    fn when(file_type: FileType, source: &str) -> String {
        let lines = source.lines().count() as u32;
        let line = source
            .lines()
            .position(|line| line.contains("call("))
            .map_or(0, |at| at as u32 + 1);
        guards(file_type, source, 1..lines, line, "call").join(", ")
    }

    #[test]
    fn conditions_are_those_of_the_source() {
        use FileType::*;
        for (file_type, source, expected) in [
            (Go, "func f() {\n\tcall()\n}\n", ""),
            (
                Go,
                "func f() {\n\tif ready {\n\t\tcall()\n\t}\n}\n",
                "if ready",
            ),
            (
                Go,
                "func f() {\n\tif ready {\n\t\tx()\n\t}\n\tcall()\n}\n",
                "",
            ),
            (
                Go,
                "func f() {\n\tif v, ok := m[k]; ok {\n\t\tcall(v)\n\t}\n}\n",
                "if v, ok := m[k]; ok",
            ),
            (
                Go,
                "func f() error {\n\tif err := g(); err != nil {\n\t\treturn err\n\t}\n\tcall()\n}\n",
                "",
            ),
            (
                Go,
                "func f() {\n\tif n == 0 {\n\t\treturn\n\t}\n\tcall()\n}\n",
                "unless n == 0",
            ),
            (
                Go,
                "func f() {\n\tswitch k {\n\tcase A:\n\t\tif x > 9 {\n\t\t\tbreak\n\t\t}\n\tcase B:\n\t\tcall()\n\t}\n}\n",
                "case B",
            ),
            (Go, "func f() {\n\tg(T{\n\t\tA: call(),\n\t})\n}\n", ""),
            (Go, "func f() {\n\tdefer call()\n}\n", "defer"),
            (
                TypeScript,
                "function f() {\n  if (a) {\n    x()\n  } else {\n    call()\n  }\n}\n",
                "else of a",
            ),
            (
                TypeScript,
                "function f() {\n  return a === 1\n    ? x()\n    : call()\n}\n",
                "else of a === 1",
            ),
            (
                TypeScript,
                "function f(s: string) {\n  if (s) return\n  call(s)\n}\n",
                "",
            ),
            (
                TypeScript,
                "function f() {\n  if (one === 1) {\n    let x\n    return x\n      ? x.then(\n          y => y)\n      : z\n  }\n  call()\n}\n",
                "unless one === 1",
            ),
            (
                Python,
                "def f():\n    if tag == '# x':  # why: so\n        a()\n    elif call():  # b\n        b()\n",
                "else of tag == '# x'",
            ),
            (
                Ruby,
                "def f\n  if ready # now\n    call()\n  end\nend\n",
                "if ready",
            ),
            (
                Bash,
                "f() {\n  if [ \"${#a}\" = 1 ]; then # one\n    call()\n  fi\n}\n",
                "if [ \"${#a}\" = 1 ]",
            ),
            (
                Python,
                "def f():\n    if first:\n        a()\n    elif call():\n        b()\n",
                "else of first",
            ),
            (
                Python,
                "def f():\n    if call():\n        a()\n    elif second:\n        b()\n",
                "",
            ),
            (
                TypeScript,
                "function f() {\n  if (first) {\n    a()\n  } else if (call()) {\n    b()\n  }\n}\n",
                "else of first",
            ),
            (
                TypeScript,
                "function f() {\n  if (first) {\n    a()\n  } else if (x && call()) {\n    b()\n  }\n}\n",
                "else of first, if x",
            ),
            (
                TypeScript,
                "function f() {\n  if (first) {\n    a()\n  } else if (second) call()\n}\n",
                "else if second",
            ),
            (
                Go,
                "func f() {\n\tif first {\n\t\ta()\n\t} else if call() {\n\t\tb()\n\t}\n}\n",
                "else of first",
            ),
            (
                Go,
                "func f() {\n\tif first {\n\t\ta()\n\t} else if second {\n\t\tcall()\n\t}\n}\n",
                "else if second",
            ),
            (
                TypeScript,
                "function f() {\n  if (many) {\n    if (x)\n      return x\n    y()\n  }\n  call()\n}\n",
                "",
            ),
            (
                TypeScript,
                "function f() {\n  open && call()\n}\n",
                "if open",
            ),
            (
                TypeScript,
                "function f() {\n  g({ a: b ? c : d, e: call() })\n}\n",
                "",
            ),
            (
                TypeScript,
                "function f() {\n  try { x() } catch (e) { call(e) }\n}\n",
                "catch e",
            ),
            (Java, "void f() {\n  if (a)\n    call();\n}\n", "if a"),
            (Java, "void f() {\n  if (a)\n    x();\n  call();\n}\n", ""),
            (CSharp, "object? f() {\n  return call();\n}\n", ""),
            (
                Php,
                "function f() {\n  while ($n > 0) { call($n); }\n}\n",
                "while $n > 0",
            ),
            (
                Python,
                "def f():\n    if a:\n        x()\n    elif b:\n        call()\n",
                "else if b",
            ),
            (
                Python,
                "def f():\n    if (\n        a\n        and b\n    ):\n        call()\n",
                "if a and b",
            ),
            (
                Python,
                "def f():\n    if not items:\n        return\n    call()\n",
                "unless not items",
            ),
            (
                Java,
                "void f() {\n  try {\n    if (a) { call(); }\n  } catch (IOException | Oops e) {\n    x();\n  }\n}\n",
                "if a, caught IOException | Oops",
            ),
            (
                Java,
                "void f() {\n  try {\n    call();\n  } catch (Oops e) {\n    x();\n    throw e;\n  }\n}\n",
                "caught Oops, rethrown",
            ),
            (
                TypeScript,
                "function f() {\n  try { call() } catch { x() }\n}\n",
                "caught",
            ),
            (
                TypeScript,
                "function f() {\n  try { call() } finally { x() }\n}\n",
                "",
            ),
            (
                Python,
                "def f():\n    try:\n        call()\n    except (KeyError, OSError) as e:\n        pass\n    except ValueError:\n        raise\n",
                "caught (KeyError, OSError) | ValueError",
            ),
            (
                Python,
                "def f():\n    try:\n        call()\n    except BaseException:\n        x()\n        raise\n    y()\n",
                "caught BaseException, rethrown",
            ),
            (
                Ruby,
                "def f\n  begin\n    call(1)\n  rescue IOError => e\n    x\n  end\nend\n",
                "caught IOError",
            ),
            (
                Python,
                "def f():\n    if a:\n        x()\n    return [\n        call(),\n    ]\n",
                "",
            ),
            (Ruby, "def f\n  call(1) unless done?\nend\n", "unless done?"),
            (
                Ruby,
                "def f\n  case kind\n  when :a\n    call(1)\n  end\nend\n",
                "case :a",
            ),
            (
                Lua,
                "function f()\n  if a then\n    x()\n  else\n    call()\n  end\nend\n",
                "else of a",
            ),
            (
                Bash,
                "f() {\n  if [ -n \"$A\" ]; then # why\n    call(\n  fi\n}\n",
                "if [ -n \"$A\" ]",
            ),
            (
                Elixir,
                "def f(x) do\n  if x do\n    call(x)\n  end\nend\n",
                "if x",
            ),
        ] {
            assert_eq!(when(file_type, source), expected, "{source}");
        }
    }
}
