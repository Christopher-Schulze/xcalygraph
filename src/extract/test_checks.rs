//! What a test does with the function it calls: it asserts on the result, expects an error, only
//! needs success or looks at the receiver afterwards. Read from the source of
//! the test when somebody asks for the tests of a symbol. What is not proven gets no word: a value
//! is followed through one assignment, never through a helper.

use std::ops::Range;

use super::paired::{Lexed, Paired};
use super::site_guards;
use crate::domain::filetype::FileType;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Result,
    Error,
    Receiver,
    Success,
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Result => "result",
            Self::Error => "error",
            Self::Receiver => "receiver",
            Self::Success => "success",
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Result => "checks result",
            Self::Error => "expects error",
            Self::Receiver => "checks receiver",
            Self::Success => "needs success",
        }
    }
}

/// What a test proves about a call, and the line that does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Check {
    pub kind: Kind,
    pub line: u32,
}

/// Reads the call of `name` on `line` of a test with the lines `body`.
pub fn check(
    file_type: FileType,
    (source, lexed): (&str, &Lexed),
    body: Range<u32>,
    line: u32,
    name: &str,
) -> Option<Check> {
    let reader = Reader::new(file_type, (source, lexed), body)?;
    let site = reader.sites(line, name).next()?;
    let reader = reader.narrowed(site)?;
    reader.read(site)
}

/// The tokens of a function, for questions about one of its calls.
pub(super) struct Reader<'t> {
    words: Paired<'t>,
    file_type: FileType,
    start: usize,
    end: usize,
}

/// Words in front of a value that change nothing about whose it is.
const PREFIXES: [&str; 7] = ["await", "return", "&", "*", "try", "yield", "!"];
/// Calls of the test itself.
const CASES: [&str; 5] = ["it", "test", "specify", "should", "scenario"];
const FAILS: [&str; 7] = [
    "Error", "Errorf", "Fatal", "Fatalf", "Fail", "FailNow", "panic",
];

/// `assertEqual`, `Assert`, `expect`, `require`, `EXPECT_EQ`, `XCTAssertEqual`
fn asserts(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    [
        "assert",
        "expect",
        "require",
        "should",
        "xctassert",
        "must_",
    ]
    .iter()
    .any(|start| lower.starts_with(start))
        // `expectAsync1(handler)` wraps a callback.
        && lower != "expectexception"
        && !lower.starts_with("expectasync")
        && !lower.starts_with("expecttype")
}

/// Calls that keep the value they get: `len(f())`, `str(f())`.
const KEEPERS: [&str; 14] = [
    "len", "str", "int", "float", "bool", "list", "tuple", "set", "dict", "sorted", "repr",
    "string", "String", "count",
];

/// `raises`, `assertRaises`, `Throws`, `assertThrows`, `toThrow`, `raise_error`
fn throws(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    lower.contains("raises") || lower.contains("throw") || lower == "raise_error"
}

impl<'t> Reader<'t> {
    pub(super) fn new(
        file_type: FileType,
        (source, lexed): (&'t str, &'t Lexed),
        body: Range<u32>,
    ) -> Option<Self> {
        let words = lexed.paired(source, || {
            let lexer = match file_type {
                #[cfg(feature = "lang-python")]
                FileType::Python => super::fast::lexer::Lexer::new_py(source.as_bytes()),
                #[cfg(feature = "lang-ruby")]
                FileType::Ruby => super::fast::lexer::Lexer::new_rb(source.as_bytes()),
                _ => site_guards::lexer(file_type, source.as_bytes())?,
            };
            Some(Paired::new(source, lexer))
        })?;
        let start = words.first_from(body.start);
        let end = words.first_from(body.end);
        (start < end).then_some(Self {
            words,
            file_type,
            start,
            end,
        })
    }

    /// The tokens of a line that spell a name.
    pub(super) fn sites(&self, line: u32, name: &str) -> impl Iterator<Item = usize> {
        let from = self.words.first_from(line).max(self.start);
        let to = self.words.first_from(line.saturating_add(1)).min(self.end);
        (from..to).filter(move |&at| self.words.at(at) == name)
    }

    pub(super) fn at(&self, at: usize) -> &'t str {
        self.words.at(at)
    }

    pub(super) fn before(&self, at: usize, steps: usize) -> &'t str {
        self.words.before(at, steps)
    }

    pub(super) fn behind(&self, at: usize) -> usize {
        self.words.behind(at)
    }

    pub(super) fn end(&self) -> usize {
        self.end
    }
}

impl Reader<'_> {
    pub(super) fn is(&self, at: usize, words: &[&str]) -> bool {
        words.contains(&self.words.at(at))
    }

    /// The part of a file that is the case around a site: `it("..", () => { .. })`.
    fn narrowed(mut self, site: usize) -> Option<Self> {
        let script = matches!(
            self.file_type,
            FileType::JavaScript | FileType::TypeScript | FileType::Dart
        );
        if !script {
            return Some(self);
        }
        let mut inner = site;
        while let Some(open) = self.around(inner) {
            let callee = self.words.before(open, 1);
            if self.is(open, &["("]) && CASES.contains(&callee) {
                self.start = open + 1;
                self.end = self.words.behind(open).min(self.end);
                return Some(self);
            }
            inner = open;
        }
        None
    }

    /// The bracket around a token, inside of the test.
    pub(super) fn around(&self, at: usize) -> Option<usize> {
        (self.start..at)
            .rev()
            .find(|&open| self.words.opens(open) && self.words.behind(open) > at)
    }

    /// The first token of the receiver chain in front of a call: `client` of `client.api.get(`.
    pub(super) fn chain_start(&self, site: usize) -> usize {
        let mut at = site;
        while at > self.start {
            let sign = self.words.at(at - 1);
            // `->` and `::` can be two tokens.
            let joined = matches!(sign, "." | "?." | "->" | "::");
            let pair = matches!((self.words.before(at, 2), sign), ("-", ">") | (":", ":"));
            if !joined && !pair {
                break;
            }
            let mut before = at - 1 - usize::from(pair);
            if before == self.start {
                break;
            }
            before -= 1;
            while matches!(self.words.at(before), ")" | "]") {
                let Some(open) = (self.start..before)
                    .rev()
                    .find(|&open| self.words.opens(open) && self.words.behind(open) == before + 1)
                else {
                    return at;
                };
                before = open.saturating_sub(usize::from(open > self.start));
                if !self.words.is_word(before) {
                    before = open;
                    break;
                }
            }
            at = before;
            // `$client`
            if at > self.start && self.is(at.wrapping_sub(1), &["$", "@"]) {
                at -= 1;
            }
        }
        while at > self.start && self.is(at.wrapping_sub(1), &PREFIXES) {
            at -= 1;
        }
        if at > self.start && self.is(at.wrapping_sub(1), &["new", "$"]) {
            at -= 1;
        }
        at
    }

    /// The token behind the call and everything chained to it.
    pub(super) fn chain_end(&self, site: usize) -> usize {
        let mut at = site + 1;
        loop {
            if self.is(at, &["!"]) && self.file_type == FileType::Rust {
                at += 1;
            } else if self.words.opens(at) && self.is(at, &["(", "["]) {
                at = self.words.behind(at);
            } else if self.is(at, &[".", "?."]) && self.words.is_word(at + 1) {
                at += 2;
            } else if self.is(at, &["?"]) && self.file_type == FileType::Rust {
                at += 1;
            } else {
                return at.min(self.end);
            }
        }
    }

    /// Whether a statement starts at a token.
    pub(super) fn starts(&self, at: usize) -> bool {
        at <= self.start
            || matches!(self.words.before(at, 1), ";" | "{" | "}")
            || self.words.line(at) > self.words.line(at - 1)
                && !matches!(self.words.before(at, 1), "(" | "," | "=" | "[" | "." | "+")
                && self.words.at(at) != "."
            || self.words.before(at, 1) == ":" && self.file_type == FileType::Python
    }

    pub(super) fn ends(&self, at: usize) -> bool {
        at >= self.end
            || matches!(self.words.at(at), ";" | "}")
            || self.words.line(at) > self.words.line(at - 1) && self.words.at(at) != "."
    }

    fn check(&self, kind: Kind, at: usize) -> Check {
        Check {
            kind,
            line: self.words.line(at),
        }
    }

    fn read(&self, site: usize) -> Option<Check> {
        // `assertLoggedIn()` is the assertion, not its object; a panic that is caught says more
        // than an error that is not looked at.
        let name = self.words.at(site);
        let catches = self.file_type == FileType::Go
            && (self.start..self.end).any(|at| self.is(at, &["recover"]));
        if asserts(name) || throws(name) || catches {
            return None;
        }
        let start = self.chain_start(site);
        let end = self.chain_end(site);
        if let Some(found) = self.asserted(start, end) {
            return found;
        }
        if let Some(found) = self.raises_block(start) {
            return found;
        }
        let mut found: Vec<Check> = Vec::new();
        let names = self.assigned(start);
        for name in &names {
            found.extend(self.later(name, end, false));
        }
        let bare = names.is_empty() && self.starts(start) && self.ends(end);
        // `f().unwrap();`
        let own = self.words.behind(site + 1);
        let unwraps = self.is(own, &["."]) && self.is(own + 1, &["unwrap", "expect"]);
        if self.file_type == FileType::Rust && bare && unwraps {
            found.push(self.check(Kind::Success, site));
        }
        if bare {
            let receiver = self.receiver(start, site);
            found.extend(receiver.and_then(|name| self.later(&name, end, true)));
        }
        found.into_iter().min()
    }

    /// `o` of `o.f()`, `this.o` by its last word.
    fn receiver(&self, start: usize, site: usize) -> Option<String> {
        let mut words = (start..site).filter(|&at| self.words.is_word(at));
        let words: Vec<&str> = words
            .by_ref()
            .map(|at| self.words.at(at))
            .filter(|word| !PREFIXES.contains(word) && !matches!(*word, "self" | "this"))
            .collect();
        // `make().f()` is nobody afterwards.
        let calls = (start..site).any(|at| self.is(at, &["("]));
        match words[..] {
            [only] if !calls => Some(only.to_owned()),
            _ => None,
        }
    }

    /// Names that take the value of a call that starts at `start`.
    fn assigned(&self, start: usize) -> Vec<String> {
        let mut sign = start;
        while sign > self.start && self.is(sign - 1, &PREFIXES) {
            sign -= 1;
        }
        if sign <= self.start
            || self.words.before(sign, 1) != "=" && self.words.before(sign, 1) != ":="
        {
            return Vec::new();
        }
        let sign = sign - 1;
        let mut names = Vec::new();
        let mut at = sign;
        // `got, err := `, `(a, b) = `, `Row row = `, `const { a } = `
        while at > self.start && self.words.line(at - 1) == self.words.line(sign) {
            at -= 1;
            if self.is(at, &[";", "{", "}"]) && !self.is(at, &["{", "}"]) {
                break;
            }
            let word = self.words.at(at);
            if self.words.is_word(at) {
                let named = matches!(self.words.at(at + 1), "," | "=" | ":=" | ")" | "}" | ":");
                if named && !matches!(word, "let" | "const" | "var" | "mut" | "_") {
                    names.push(word.to_owned());
                }
            } else if !matches!(
                word,
                "," | "(" | ")" | "{" | "}" | ":" | "$" | "<" | ">" | "?" | "[" | "]"
            ) {
                break;
            }
        }
        names
    }

    /// Tokens of `<E>` in front of a bracket.
    fn generics(&self, open: usize) -> usize {
        if self.words.before(open, 1) != ">" {
            return 0;
        }
        let back = (self.start..open).rev().take(12);
        back.into_iter()
            .find(|&at| self.is(at, &["<"]))
            .map_or(0, |at| open - at)
    }

    /// The assertion around a call: `Some(None)` where the call stands in one that says nothing.
    #[allow(clippy::option_option)]
    fn asserted(&self, start: usize, end: usize) -> Option<Option<Check>> {
        // `assert f() == 1` of Python has no brackets.
        if self.file_type == FileType::Python {
            let line = self.words.line(start);
            let first = (self.start..=start)
                .rev()
                .take_while(|&at| self.words.line(at) == line);
            let first = first.last().unwrap_or(start);
            if self.is(first, &["assert"]) {
                let mut inner = start;
                while let Some(open) = self.around(inner).filter(|&open| open > first) {
                    let callee = self.words.before(open, 1);
                    let called = self.words.is_word(open - 1)
                        && !self.is(
                            open.wrapping_sub(1),
                            &["assert", "not", "and", "or", "in", "is"],
                        );
                    if !self.is(open, &["("]) || called && !KEEPERS.contains(&callee) {
                        return Some(None);
                    }
                    inner = open;
                }
                return Some(Some(self.check(Kind::Result, first)));
            }
        }
        let mut inner = start;
        while let Some(open) = self.around(inner) {
            if self.is(open, &["{"]) {
                // A body between: only one that is an argument itself (`expect(() => { f() })`).
                let passed = self
                    .around(open)
                    .is_some_and(|outer| self.is(outer, &["("]));
                if !passed {
                    return None;
                }
                inner = open;
                continue;
            }
            let bang = usize::from(self.words.before(open, 1) == "!") + self.generics(open);
            let callee = self.words.before(open, 1 + bang);
            // `[f()]` and `{ a: f() }` build a value to compare with.
            if !self.is(open, &["("]) {
                return Some(None);
            }
            if !self.words.is_word(open - 1 - bang.min(open - 1))
                || self.is(open.wrapping_sub(1), &["if"])
            {
                inner = open;
                continue;
            }
            // `Assert.Equal(..)`
            let owner = match self.words.before(open, 2 + bang) {
                "." => self.words.before(open, 3 + bang),
                _ => "",
            };
            let close = self.words.behind(open);
            if throws(callee) {
                return Some(Some(self.check(Kind::Error, open)));
            }
            if asserts(callee) || asserts(owner) {
                return Some(self.verdict(open, close, start, end, callee));
            }
            // `checkContains(t, output, "a")`: a helper of the test that can fail it.
            if self.file_type == FileType::Go
                && (open..close).any(|at| {
                    self.is(at, &["t", "tb"])
                        && self.is(at.wrapping_sub(1), &["(", ","])
                        && self.is(at + 1, &[")", ","])
                })
            {
                let error = self.words.at(start).to_ascii_lowercase().contains("err");
                return Some((!error).then(|| self.check(Kind::Result, open)));
            }
            if !KEEPERS.contains(&callee) {
                return Some(None);
            }
            inner = open;
        }
        // `f.must_equal 1`, `f().should eq(1)`
        let matcher = (start..end).find(|&at| self.words.is_word(at) && asserts(self.words.at(at)));
        matcher
            .filter(|_| {
                matches!(
                    self.file_type,
                    FileType::Ruby | FileType::Php | FileType::CSharp
                )
            })
            .map(|at| Some(self.check(Kind::Result, at)))
    }

    /// What an assertion with its arguments between two brackets says about a value inside.
    fn verdict(
        &self,
        open: usize,
        close: usize,
        start: usize,
        end: usize,
        callee: &str,
    ) -> Option<Check> {
        let lower = callee.to_ascii_lowercase();
        let status = (start..end).any(|at| self.is(at, &["ok", "OK"]) && self.is(at + 1, &["("]));
        let error = self.words.at(start).to_ascii_lowercase().contains("err");
        let some = |words: &[&str]| (start..end).any(|at| self.is(at, words));
        let denied = lower.ends_with("false") || self.is(start, &["!"]);
        let has = |words: &[&str]| (end.min(close)..close).any(|at| self.is(at, words));
        let inside = |words: &[&str]| (open..close).any(|at| self.is(at, words));
        let kind = if lower.contains("noerr") || lower.ends_with("_ok") {
            Kind::Success
        } else if status || error && some(&["is_none", "is_some"]) {
            let failed = some(&["is_some"]);
            match failed != denied {
                true => Kind::Error,
                false => Kind::Success,
            }
        } else if inside(&["is_err", "unwrap_err"]) {
            Kind::Error
        } else if inside(&["is_ok"]) && !has(&["=", ","]) {
            Kind::Success
        } else if lower == "expect" && self.file_type == FileType::Dart {
            match (start..close).any(|at| throws(self.words.at(at))) {
                true => Kind::Error,
                false => Kind::Result,
            }
        } else if lower == "expect" {
            // `expect(x)` alone says nothing; the matcher follows.
            if !matches!(self.words.at(close), "." | "-") && self.file_type != FileType::Ruby {
                return None;
            }
            let mut matchers = Vec::new();
            let mut at = close;
            while at < self.end && !(self.ends(at) && at > close) {
                if self.words.is_word(at) {
                    matchers.push(self.words.at(at));
                }
                at = if self.words.opens(at) {
                    self.words.behind(at)
                } else {
                    at + 1
                };
            }
            let negated = matchers
                .iter()
                .any(|word| matches!(*word, "not" | "to_not" | "not_to"));
            let error = matchers
                .iter()
                .any(|word| throws(word) || *word == "rejects");
            match (error, negated) {
                (true, true) => Kind::Success,
                (true, false) => Kind::Error,
                _ => Kind::Result,
            }
        } else if matches!(callee, "NoError" | "NotPanics" | "assertDoesNotThrow") {
            Kind::Success
        } else if matches!(
            callee,
            "Error" | "ErrorIs" | "ErrorAs" | "EqualError" | "ErrorContains"
        ) {
            Kind::Error
        } else {
            Kind::Result
        };
        Some(self.check(kind, open))
    }

    /// `with pytest.raises(E): f()`: the call is the only statement of the block; beside others
    /// nothing says which one fails.
    #[allow(clippy::option_option)]
    fn raises_block(&self, start: usize) -> Option<Option<Check>> {
        if self.file_type != FileType::Python {
            return None;
        }
        let lines: Vec<&str> = self.words.text.lines().collect();
        let width = |text: &str| text.len() - text.trim_start().len();
        let at = self.words.line(start) as usize - 1;
        let raises = |text: &str| {
            let text = text.trim_start();
            let head = text.strip_prefix("async ").unwrap_or(text);
            head.starts_with("with ") && throws(head.split(':').next().unwrap_or(""))
        };
        let own = lines.get(at)?;
        if raises(own) {
            return Some(Some(self.check(Kind::Error, start)));
        }
        let head = (0..at)
            .rev()
            .find(|&line| !lines[line].trim().is_empty() && width(lines[line]) < width(own))?;
        if !raises(lines[head]) {
            return None;
        }
        let body = lines[head + 1..]
            .iter()
            .take_while(|text| text.trim().is_empty() || width(text) > width(lines[head]));
        let first = body.clone().find(|text| !text.trim().is_empty())?;
        let statements = body.filter(|text| {
            !text.trim().is_empty()
                && width(text) == width(first)
                && !text.trim_start().starts_with([')', ']', '}'])
        });
        Some((statements.count() == 1).then(|| Check {
            kind: Kind::Error,
            line: head as u32 + 1,
        }))
    }

    /// The first assertion behind `from` that names a value; `parts`: only its members count.
    fn later(&self, name: &str, from: usize, parts: bool) -> Option<Check> {
        let mut found: Vec<Check> = Vec::new();
        let mut at = from;
        while at < self.end {
            if self.words.at(at) != name || self.words.before(at, 1) == "." {
                at += 1;
                continue;
            }
            let next = self.words.at(at + 1);
            // Another value from here on.
            let set = matches!(next, "=" | ":=") && self.words.at(at + 2) != "=";
            if set && !parts {
                break;
            }
            let used = !parts || matches!(next, "." | "?." | "[" | "-");
            if used {
                let end = self.chain_end(at);
                let mut kind = self
                    .asserted(at, end)
                    .flatten()
                    .or_else(|| self.compared(at, name));
                // `item = basket.items[0]` hands a part on, once.
                if parts && kind.is_none() {
                    let held = self.assigned(at).into_iter();
                    kind = held.filter_map(|name| self.later(&name, end, false)).min();
                }
                // That a later call succeeds says nothing about the receiver.
                let kind = kind.filter(|check| !parts || check.kind != Kind::Success);
                found.extend(kind.map(|check| match parts {
                    true => Check {
                        kind: Kind::Receiver,
                        line: check.line,
                    },
                    false => check,
                }));
            }
            at += 1;
        }
        found.into_iter().min()
    }

    /// `if got != want { t.Errorf(..) }` of Go, `if err == nil { t.Fatal() }`.
    fn compared(&self, at: usize, name: &str) -> Option<Check> {
        if self.file_type != FileType::Go {
            return None;
        }
        let head = (self.start..at)
            .rev()
            .take_while(|&before| !self.is(before, &["{", "}"]))
            .find(|&before| self.is(before, &["if"]))?;
        let open = (at..self.end).find(|&open| self.is(open, &["{"]))?;
        let close = self.words.behind(open);
        let fails = (open..close).any(|at| {
            FAILS.contains(&self.words.at(at))
                && matches!(
                    self.words.before(at, 2),
                    "t" | "b" | "f" | "tb" | "require" | "assert"
                )
        });
        if !fails {
            return None;
        }
        let sign = (at + 1..open).take(3).map(|at| self.words.at(at));
        let sign: String = sign.collect();
        let kind = if sign.starts_with("!=nil") {
            Kind::Success
        } else if sign.starts_with("==nil") {
            Kind::Error
        } else {
            Kind::Result
        };
        // `if err != nil` of a value that is no error asks for the value.
        let error = name.to_ascii_lowercase().contains("err");
        let kind = match (kind, error) {
            (Kind::Success | Kind::Error, false) => Kind::Result,
            (kind, _) => kind,
        };
        Some(self.check(kind, head))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_says_what_it_does_with_a_call() {
        use FileType::{CSharp, Go, JavaScript, Php, Python, Ruby, Rust, TypeScript};
        let mut wrong: Vec<String> = Vec::new();
        for (file_type, source, expected) in [
            (Python, "assert f() == 1", "result"),
            (Python, "x = f()\nassert x.a", "result"),
            (Python, "x = f()\nx = 2\nassert x", ""),
            (Python, "with pytest.raises(E):\n    f()\n", "error"),
            (Python, "with raises(E):\n    g()\n    f()\n", ""),
            (Python, "with raises(E):\n    f()\n    g()\n", ""),
            (
                Python,
                "try:\n    f()\nexcept E as e:\n    assert e.x\n",
                "",
            ),
            (Python, "f()\nassert True", ""),
            (Python, "o.f()\nassert o.n == 1", "receiver"),
            (Python, "assert o.n == 0\no.f()", ""),
            (Python, "x = g(f())\nassert x", ""),
            (Python, "self.assertEqual(f(1), 2)", "result"),
            (Python, "self.assertRaises(E, f, 1)", "error"),
            (
                Go,
                "got := f()\nif got != w {\n\tt.Errorf(\"a\")\n}",
                "result",
            ),
            (
                Go,
                "if got := f(); got != w {\n\tt.Errorf(\"a\")\n}",
                "result",
            ),
            (
                Go,
                "_, err := f()\nif err != nil {\n\tt.Fatal(err)\n}",
                "success",
            ),
            (Go, "err := f()\nif err == nil {\n\tt.Fatal(1)\n}", "error"),
            (
                Go,
                "got, err := f()\nif err != nil {\n\tt.Fatal(err)\n}\nif got != 1 {\n\tt.Error()\n}",
                "result",
            ),
            (Go, "_, err := f()\nhelper(err, t)", ""),
            (Go, "got := f()\nif got != w {\n\tlog.Println()\n}", ""),
            (Go, "_, err := f()\nrequire.NoError(t, err)", "success"),
            (Go, "err := f()\nassert.Error(t, err)", "error"),
            (Rust, "assert_eq!(1, f());", "result"),
            (Rust, "let x = f().unwrap();\nassert_eq!(1, x);", "result"),
            (Rust, "f().unwrap();", "success"),
            (Rust, "assert!(f().is_err());", "error"),
            (Rust, "let x = f();\nassert!(x.is_err());", "error"),
            (Rust, "f();\ng();", ""),
            (Rust, "b.f(1).build().run().unwrap();", ""),
            (
                Rust,
                "let (_, err) = f();\nassert!(err.is_some());",
                "error",
            ),
            (Rust, "let x = make(f());\nassert_eq!(1, x);", ""),
            (
                Go,
                "defer func() { if recover() == nil { t.Error() } }()\n_, err := f()\nif err != nil {\n\tt.Fatal(err)\n}",
                "",
            ),
            (Go, "out := f()\ncheckContains(t, out, \"a\")", "result"),
            (Go, "err := f()\ncheckContains(t, err)", ""),
            (Python, "assert g(f()) == 1", ""),
            (Python, "assert len(f()) == 1", "result"),
            (Python, "assert x == [f()]", ""),
            (FileType::Cpp, "EXPECT_TRUE(o.f(1).ok());", "success"),
            (FileType::Cpp, "ASSERT_TRUE(!o.f(1).ok());", "error"),
            (FileType::Cpp, "ASSERT_EQ(1, o.f(1));", "result"),
            (Php, "$this->assertSee(route('a', $o->f()));", ""),
            (Php, "$this->assertSame(['a' => $o->f()], $x);", ""),
            (
                FileType::Dart,
                "test('a', () { expect(f(), 1); });",
                "result",
            ),
            (
                FileType::Dart,
                "test('a', () { expect(expectAsync1(f(1)), g); });",
                "",
            ),
            (
                TypeScript,
                "it('a', () => { expect(f()).toBe(1) })",
                "result",
            ),
            (
                TypeScript,
                "it('a', () => { expect(() => f()).toThrow() })",
                "error",
            ),
            (
                TypeScript,
                "it('a', () => { expect(() => f()).not.toThrow() })",
                "success",
            ),
            (TypeScript, "it('a', () => { expect(f()) })", ""),
            (
                JavaScript,
                "it('a', async () => { await expect(f()).rejects.toThrow() })",
                "error",
            ),
            (
                JavaScript,
                "it('a', async () => {\n  const r = await f()\n  expect(r.a).toBe(1)\n})",
                "result",
            ),
            (
                JavaScript,
                "it('a', () => { f() })\nit('b', () => { expect(x).toBe(1) })",
                "",
            ),
            (JavaScript, "f()", ""),
            (CSharp, "Assert.Throws<E>(() => o.f());", "error"),
            (CSharp, "o.f();\nAssert.Equal(1, o.N);", "receiver"),
            (
                CSharp,
                "o.f();\nvar first = o.Items.Single();\nAssert.Equal(1, first.Id);",
                "receiver",
            ),
            (CSharp, "o.f();\nmock.Received().Save();", ""),
            (
                CSharp,
                "var r = await o.f();\nAssert.Equal(1, r.N);",
                "result",
            ),
            (CSharp, "var r = o.f();\nr.N.ShouldBe(1);", "result"),
            (Php, "expect(f())->toBe(1);", "result"),
            (Php, "$r = $o->f();\n$this->assertSame(1, $r);", "result"),
            (Ruby, "expect(f(1)).to eq(1)", "result"),
            (Ruby, "assert_equal 1, f(1)", ""),
        ] {
            let lines = source.lines().count() as u32;
            let line = source.lines().position(|line| {
                line.match_indices('f').any(|(at, _)| {
                    let bytes = line.as_bytes();
                    let own = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
                    own && matches!(bytes.get(at + 1), Some(b'(' | b','))
                })
            });
            let line = line.map_or(1, |at| at as u32 + 1);
            let found = check(
                file_type,
                (source, &Lexed::default()),
                1..lines + 1,
                line,
                "f",
            );
            let found = found.map_or("", |check| check.kind.id());
            if found != expected {
                wrong.push(format!("{found:?} for {expected:?}: {source}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }
}
