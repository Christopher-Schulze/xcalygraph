//! Where a test proves something about the type of a name: `x instanceof T`, `isT(x)`,
//! `assertT(x)`, `x.kind === "t"` and the cases of `switch (x.kind)`. It holds in the rest of its
//! `&&` or `||` chain, in the branch it guards and behind `if (!isT(x)) return`. Read from the
//! tokens, once for both extraction paths.

use super::fast::lexer::Tok;
use super::js_types::Reader;
use crate::domain::facts::{Binding, NARROWED_PREFIX, NO_BYTE};

/// A guarded range is read for writes of its name at most this far.
const MAX_GUARDED_BYTES: usize = 1 << 16;
/// A chain of operators or `else if` is followed over this many tokens outside brackets.
const MAX_CHAIN_TOKENS: usize = 512;
/// `a ? b : c ? d : e` is followed over this many arms.
const MAX_ARMS: usize = 128;
/// More literals than this decide nothing.
const MAX_LITERALS: usize = 32;

#[derive(Debug, Clone)]
pub(super) struct Guard {
    pub name: String,
    pub type_name: String,
    pub position: usize,
    pub line: u32,
    pub start: usize,
    pub end: usize,
}

impl Guard {
    /// The binding of the guarded range, which ends at the first write of the name.
    pub fn binding(self, source: &[u8], scope: Option<u32>) -> Option<Binding> {
        let end = self.end.min(self.start.saturating_add(MAX_GUARDED_BYTES));
        let guarded = source.get(self.start..end)?;
        // A write of `a` or `a.b` ends what is known of `a.b.c`.
        let end = memchr::memchr_iter(b'.', self.name.as_bytes())
            .chain(std::iter::once(self.name.len()))
            .filter_map(|length| {
                let at = first_write(guarded, &self.name.as_bytes()[..length])?;
                Some(at + assigned_value(&guarded[at + length..]))
            })
            .min()
            .map_or(end, |at| self.start + at);
        let visibility = u32::try_from(self.start).ok()?..u32::try_from(end).ok()?;
        (!visibility.is_empty()).then(|| Binding {
            scope,
            name: self.name.into(),
            type_name: self.type_name.into(),
            line: self.line,
            visibility: Some(visibility),
            value_byte: u32::try_from(self.position).unwrap_or(NO_BYTE),
            declared: true,
        })
    }
}

/// The first place that assigns the name or binds it anew: `x = ..`, `let x`, `[x] = ..`,
/// `{ a, x } = ..`, `for (x of ..)`, `catch (x)`.
pub(super) fn first_write(text: &[u8], name: &[u8]) -> Option<usize> {
    let word =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'.' | 128..);
    memchr::memmem::find_iter(text, name).find(|&at| {
        let (before, rest) = (&text[..at], &text[at + name.len()..]);
        if before.last().is_some_and(|&byte| word(byte)) {
            return false;
        }
        let after = rest.trim_ascii_start();
        let before = before.trim_ascii_end();
        let keyword = |text: &[u8], keyword: &[u8]| {
            text.strip_suffix(keyword)
                .is_some_and(|rest| !rest.last().is_some_and(|&byte| word(byte)))
        };
        let caught = before
            .strip_suffix(b"(")
            .is_some_and(|before| keyword(before.trim_ascii_end(), b"catch"));
        let declared = [&b"let"[..], b"const", b"var"]
            .iter()
            .any(|declaration| keyword(before, declaration));
        let iterated = after.len() < rest.len()
            && [&b"of"[..], b"in"].iter().any(|loops| {
                after
                    .strip_prefix(*loops)
                    .is_some_and(|rest| !rest.first().is_some_and(|&byte| word(byte)))
            });
        caught || declared || iterated || assigns(after) || in_assigned_pattern(after)
    })
}

/// Length of ` = value` behind an assigned name: `x = x.next()` still reads the old `x`.
fn assigned_value(text: &[u8]) -> usize {
    if !assigns(text.trim_ascii_start()) {
        return 0;
    }
    let mut depth = 0_usize;
    text.iter()
        .position(|byte| {
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth == 0 => return true,
                b')' | b']' | b'}' => depth -= 1,
                _ => {}
            }
            depth == 0 && matches!(byte, b';' | b'\n')
        })
        .unwrap_or(text.len())
}

fn assigns(text: &[u8]) -> bool {
    text.first() == Some(&b'=') && !matches!(text.get(1), Some(b'=' | b'>'))
}

/// Whether the brackets around a name that `text` follows are the left side of an assignment
/// or of `for (.. of ..)`. A pattern longer than the limit counts as one.
fn in_assigned_pattern(text: &[u8]) -> bool {
    const MAX_PATTERN_BYTES: usize = 1024;
    if !matches!(text.first(), Some(b',' | b'}' | b']')) {
        return false;
    }
    let mut depth = 0usize;
    for (at, byte) in text.iter().enumerate().take(MAX_PATTERN_BYTES) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b']' | b'}' => {
                let after = text[at + 1..].trim_ascii_start();
                if assigns(after) || after.starts_with(b"of ") || after.starts_with(b"in ") {
                    return true;
                }
                if !matches!(after.first(), Some(b',' | b'}' | b']')) {
                    return false;
                }
            }
            b')' | b';' => return false,
            _ => {}
        }
    }
    text.len() > MAX_PATTERN_BYTES
}

/// A test of one name.
struct Test {
    /// Tokens of the tested name.
    name: (usize, usize),
    /// What its success proves, as behind [`NARROWED_PREFIX`].
    proves: String,
    /// Tokens of the whole test.
    first: usize,
    last: usize,
    /// A call or bracket, which `!` can stand before.
    closed: bool,
}

/// What stands beside an operand.
#[derive(PartialEq, Eq)]
enum Joint {
    /// The expression starts or ends here.
    Edge,
    And,
    Or,
    Question,
}

/// Where a test holds.
#[derive(Default)]
struct Reach {
    /// Bytes behind which and up to which it holds.
    ranges: Vec<(usize, usize)>,
    /// The `a || b || c` it is a part of, if only all of its parts together prove something.
    alternatives: Option<(usize, usize)>,
}

const UNPAIRED: usize = usize::MAX;

pub(super) fn guards(reader: &Reader<'_, '_>) -> Vec<Guard> {
    let mut pairs = vec![UNPAIRED; reader.tokens.len()];
    let mut open: Vec<usize> = Vec::new();
    let mut candidates = Vec::new();
    for (at, token) in reader.tokens.iter().enumerate() {
        let first = reader.source.as_bytes().get(token.start as usize);
        match (token.kind, first) {
            (Tok::RawStr, _) if reader.text(at).ends_with("${") => open.push(at),
            (Tok::Punct, Some(b'(' | b'[' | b'{')) => open.push(at),
            (Tok::Punct, Some(&close @ (b')' | b']' | b'}'))) => {
                let opens = |at: usize| match reader.text(at) {
                    "(" => b')',
                    "[" => b']',
                    _ => b'}',
                };
                // Text between JSX tags may hold a bracket without its partner.
                if let Some(depth) = open.iter().rposition(|&at| opens(at) == close) {
                    pairs[open[depth]] = at;
                    pairs[at] = open[depth];
                    open.truncate(depth);
                }
            }
            (Tok::Punct, Some(b'=')) if reader.typed => {
                if reader.text(at + 1) == "=" && !matches!(reader.text(at.wrapping_sub(1)), "=") {
                    candidates.push(at);
                }
            }
            (Tok::Word, Some(b'i')) => {
                let text = reader.text(at);
                if text == "instanceof" || reader.typed && is_predicate(text) {
                    candidates.push(at);
                }
            }
            (Tok::Word, Some(b'a' | b'e')) if reader.typed && asserts(reader.text(at)) => {
                candidates.push(at);
            }
            (Tok::Word, Some(b's')) if reader.typed && reader.text(at) == "switch" => {
                candidates.push(at);
            }
            _ => {}
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    open.clear();
    let mut outer = Vec::with_capacity(pairs.len());
    for (at, &pair) in pairs.iter().enumerate() {
        if pair != UNPAIRED && pair < at {
            open.pop();
        }
        outer.push(open.last().copied().unwrap_or(UNPAIRED));
        if pair != UNPAIRED && pair > at {
            open.push(at);
        }
    }
    let tests = Tests {
        reader,
        pairs,
        outer,
    };
    let mut found = Vec::new();
    // Tests that prove something only beside each other: `isDisk(x) || isLamp(x)`.
    let mut beside: Vec<((usize, usize), Test)> = Vec::new();
    for at in candidates {
        match reader.text(at) {
            "switch" => tests.cases(at, &mut found),
            word if asserts(word) => tests.asserted(at, &mut found),
            _ => {
                let Some(test) = tests.test(at) else { continue };
                let holds = tests.reach(&test, true);
                tests.report(&test, &holds.ranges, true, &mut found);
                let fails = tests.reach(&test, false);
                tests.report(&test, &fails.ranges, false, &mut found);
                beside.extend(holds.alternatives.map(|chain| (chain, test)));
            }
        }
    }
    while let Some((chain, first)) = beside.pop() {
        let mut parts = vec![first];
        while beside.last().is_some_and(|other| other.0 == chain) {
            parts.extend(beside.pop().map(|other| other.1));
        }
        let name = tests.name(parts[0].name);
        if parts.len() == tests.operands(chain)
            && parts.iter().all(|it| tests.name(it.name) == name)
        {
            parts.sort_unstable_by_key(|part| part.first);
            let proofs: Vec<&str> = parts.iter().map(|part| part.proves.as_str()).collect();
            let joined = Test {
                name: parts[0].name,
                proves: proofs.join(" || "),
                first: chain.0,
                last: chain.1,
                closed: false,
            };
            let holds = tests.reach(&joined, true);
            tests.report(&joined, &holds.ranges, true, &mut found);
        }
    }
    found
}

/// `isDisk`, `is_disk`: by convention a function that tests its argument.
fn is_predicate(word: &str) -> bool {
    word.strip_prefix("is")
        .is_some_and(|rest| rest.starts_with(|ch: char| ch.is_uppercase() || ch == '_'))
}

/// `assert`, `assertDisk`, `ensureDisk`: a function that returns only where its test holds.
fn asserts(word: &str) -> bool {
    ["assert", "ensure"].iter().any(|start| {
        word.strip_prefix(start)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(|ch: char| ch.is_uppercase()))
    })
}

struct Tests<'r, 's, 't> {
    reader: &'r Reader<'s, 't>,
    /// The partner of every bracket.
    pairs: Vec<usize>,
    /// The bracket that every token stands in.
    outer: Vec<usize>,
}

impl Tests<'_, '_, '_> {
    fn text(&self, at: usize) -> &str {
        self.reader.text(at)
    }

    fn before(&self, at: usize) -> Option<usize> {
        self.reader.before(at)
    }

    fn after(&self, at: usize) -> usize {
        self.reader.after(at)
    }

    fn pair(&self, at: usize) -> Option<usize> {
        self.pairs.get(at).copied().filter(|&at| at != UNPAIRED)
    }

    fn start(&self, at: usize) -> usize {
        self.reader
            .tokens
            .get(at)
            .map_or(self.reader.source.len(), |token| token.start as usize)
    }

    fn end(&self, at: usize) -> usize {
        self.reader
            .tokens
            .get(at)
            .map_or(self.reader.source.len(), |token| token.end as usize)
    }

    fn is_word(&self, at: usize) -> bool {
        self.reader
            .tokens
            .get(at)
            .is_some_and(|token| token.kind == Tok::Word)
    }

    /// The tested name as references write it, without `?` and `!`.
    fn name(&self, (first, last): (usize, usize)) -> String {
        (first..=last)
            .map(|at| self.text(at))
            .filter(|part| !matches!(*part, "?" | "!"))
            .collect()
    }

    /// First token of the name or member chain that ends with the token `last`.
    fn chain_start(&self, last: usize) -> Option<usize> {
        let mut first = last;
        loop {
            if !self.is_word(first) {
                return None;
            }
            let mut before = first.checked_sub(1);
            if let Some(hash) = before.filter(|&at| self.text(at) == "#") {
                before = hash.checked_sub(1);
            }
            let Some(dot) = before.filter(|&at| self.text(at) == ".") else {
                return Some(first);
            };
            first = dot.checked_sub(1)?;
            if matches!(self.text(first), "?" | "!") {
                first = first.checked_sub(1)?;
            }
        }
    }

    /// Last token of the name or member chain that starts with the token `first`.
    fn chain_end(&self, first: usize) -> Option<usize> {
        let mut last = first;
        loop {
            if !self.is_word(last) {
                return None;
            }
            let mut dot = last + 1;
            if matches!(self.text(dot), "?" | "!") && self.text(dot + 1) == "." {
                dot += 1;
            }
            if self.text(dot) != "." {
                return Some(last);
            }
            last = dot + 1;
            if self.text(last) == "#" {
                last += 1;
            }
        }
    }

    /// The test around the operator or function name at `at`.
    fn test(&self, at: usize) -> Option<Test> {
        match self.text(at) {
            "instanceof" => {
                let last_name = self.before(at)?;
                let first = self.chain_start(last_name)?;
                let class = self.after(at);
                let last = self.chain_end(class)?;
                (self.text(last_name) != "this").then(|| Test {
                    name: (first, last_name),
                    proves: format!("of {}", self.name((class, last))),
                    first,
                    last,
                    closed: false,
                })
            }
            "=" => self.compared(at),
            _ => self.called(at),
        }
    }

    /// `x.kind === "disk"`; `!==` proves the opposite, so its literal is marked.
    fn compared(&self, at: usize) -> Option<Test> {
        let differs = self.text(at.checked_sub(1)?) == "!";
        if matches!(self.text(at.checked_sub(1)?), "<" | ">") {
            return None;
        }
        let sign = if differs { at - 1 } else { at };
        let key = self.before(sign)?;
        let first = self.chain_start(key)?;
        let name = (first, self.owner(key)?);
        let mut value = at + 1;
        while self.text(value) == "=" {
            value += 1;
        }
        let value = self.after(value - 1);
        let (literal, last) = self.literal(value)?;
        let sign = if differs { "!" } else { "" };
        Some(Test {
            name,
            proves: format!("{sign}eq {} {literal}", self.text(key)),
            first,
            last,
            closed: false,
        })
    }

    /// Last token of the chain in front of the member `key`; nothing is learned about `this`.
    fn owner(&self, key: usize) -> Option<usize> {
        let dot = key.checked_sub(1).filter(|&at| self.text(at) == ".")?;
        let last = dot.checked_sub(1)?;
        let last = if matches!(self.text(last), "?" | "!") {
            last.checked_sub(1)?
        } else {
            last
        };
        (self.is_word(last) && self.text(last) != "this").then_some(last)
    }

    /// A string, `Kind.Disk`, `true` or `false`, and its last token.
    fn literal(&self, at: usize) -> Option<(String, usize)> {
        let token = self.reader.tokens.get(at)?;
        match token.kind {
            Tok::Str | Tok::Rune => {
                let text = self.text(at);
                let inner = text.get(1..text.len().checked_sub(1)?)?;
                (!inner.contains(['|', '\\'])).then(|| (format!("'{inner}'"), at))
            }
            Tok::Word => {
                let last = self.chain_end(at)?;
                (last > at || matches!(self.text(at), "true" | "false"))
                    .then(|| (self.name((at, last)), last))
            }
            _ => None,
        }
    }

    /// `isDisk(x)`, `guards.isDisk(x, deep)` and `x.isDisk()`.
    fn called(&self, at: usize) -> Option<Test> {
        let open = self.after(at);
        let close = self.pair(open).filter(|_| self.text(open) == "(")?;
        let first = self.chain_start(at)?;
        let callee = self.name((first, at));
        let argument = self.after(open);
        let (name, proves) = if argument == close {
            ((first, self.owner(at)?), format!("is {callee}()"))
        } else {
            let last = self.chain_end(argument)?;
            let next = self.after(last);
            (matches!(self.text(next), "," | ")") && self.text(last) != "this")
                .then(|| ((argument, last), format!("is {callee}")))?
        };
        Some(Test {
            name,
            proves,
            first,
            last: close,
            closed: true,
        })
    }

    /// `assertDisk(x);` and `assert(x instanceof Disk);` hold up to the end of the block.
    fn asserted(&self, at: usize, found: &mut Vec<Guard>) {
        let Some(test) = self.called(at) else { return };
        let Some(rest) = self.rest(test.first, test.last) else {
            return;
        };
        let test = Test {
            proves: format!("assert{}", test.proves),
            ..test
        };
        self.report(&test, &[rest], true, found);
    }

    /// The bytes behind a statement that is a call, up to the end of the block around it.
    fn rest(&self, first: usize, last: usize) -> Option<(usize, usize)> {
        let next = self.after(last);
        let over = matches!(self.text(next), ";" | "}" | "") || self.reader.ends(next, last);
        if !over || !self.is_direct(first) {
            return None;
        }
        Some((self.end(last), self.block_end(next)))
    }

    /// Whether the statement that starts at `at` stands in a block or the file itself.
    fn is_direct(&self, at: usize) -> bool {
        let Some(before) = self.before(at) else {
            return true;
        };
        let starts = match self.text(before) {
            "{" | ";" => true,
            ")" => self
                .pair(before)
                .and_then(|open| self.before(open))
                .is_none_or(|head| {
                    !matches!(self.text(head), "if" | "while" | "for" | "with")
                        && self.is_next_line(before, at)
                }),
            "}" => true,
            "else" | "do" | ":" => false,
            _ => self.is_next_line(before, at),
        };
        starts
            && self.enclosing(at).is_none_or(|open| {
                let head = self.before(open).filter(|&at| self.text(at) == ")");
                let head = head.and_then(|close| self.pair(close));
                self.text(open) == "{"
                    && head
                        .and_then(|open| self.before(open))
                        .is_none_or(|word| self.text(word) != "switch")
            })
    }

    fn is_next_line(&self, before: usize, at: usize) -> bool {
        let line = |at: usize| self.reader.tokens.get(at).map(|token| token.line);
        line(before) < line(at)
    }

    /// The bracket that opens the block around `at`.
    fn enclosing(&self, at: usize) -> Option<usize> {
        self.outer.get(at).copied().filter(|&at| at != UNPAIRED)
    }

    fn opens(&self, at: usize) -> bool {
        matches!(self.text(at), "(" | "[" | "{") || self.text(at).ends_with("${")
    }

    fn closes(&self, at: usize) -> bool {
        matches!(self.text(at), ")" | "]" | "}")
    }

    /// Byte at which the block that `at` stands in ends, or that `at` itself ends.
    fn block_end(&self, at: usize) -> usize {
        if at < self.reader.tokens.len() && self.closes(at) {
            return self.end(at);
        }
        self.enclosing(at)
            .and_then(|open| self.pair(open))
            .map_or(self.reader.source.len(), |close| self.end(close))
    }

    /// What stands before the operand that starts at `first`.
    fn joint_before(&self, first: usize) -> Option<Joint> {
        let Some(before) = self.before(first) else {
            return Some(Joint::Edge);
        };
        let earlier = before.checked_sub(1).map_or("", |at| self.text(at));
        match self.text(before) {
            "(" | "[" | "{" | "}" | "," | ";" | ":" => Some(Joint::Edge),
            "&" => (earlier == "&").then_some(Joint::And),
            "|" => (earlier == "|").then_some(Joint::Or),
            "?" => (earlier != "?").then_some(Joint::Edge),
            ">" => (earlier == "=").then_some(Joint::Edge),
            "=" => (!matches!(earlier, "=" | "!" | "<" | ">")).then_some(Joint::Edge),
            "return" | "case" | "throw" | "else" | "do" | "default" | "yield" => Some(Joint::Edge),
            text if text.ends_with("${") => Some(Joint::Edge),
            _ => (self.is_next_line(before, first) && self.is_operand_end(before))
                .then_some(Joint::Edge),
        }
    }

    /// What stands behind the operand that ends with `last`.
    fn joint_behind(&self, last: usize) -> Option<Joint> {
        let next = self.after(last);
        let later = self.text(next + 1);
        match self.text(next) {
            ")" | "]" | "}" | "," | ";" | ":" | "" => Some(Joint::Edge),
            "&" => (later == "&").then_some(Joint::And),
            "|" => (later == "|").then_some(Joint::Or),
            "?" => (!matches!(later, "?" | ".")).then_some(Joint::Question),
            _ => self.is_over(next, last).then_some(Joint::Edge),
        }
    }

    fn is_operand_end(&self, at: usize) -> bool {
        self.closes(at)
            || self.reader.tokens[at].kind != Tok::Punct
                && !matches!(
                    self.text(at),
                    "in" | "of" | "instanceof" | "as" | "satisfies"
                )
    }

    /// Whether a line break in front of `at` ends the expression up to `last`.
    fn is_over(&self, at: usize, last: usize) -> bool {
        self.reader.ends(at, last)
            && (self.is_operand_end(last) || self.text(last) == "!")
            && !matches!(self.text(at), "in" | "instanceof" | "as" | "satisfies")
    }

    /// Last token of the `&&` chain that goes on behind `last`, or of everything joined by `||`.
    fn chain_last(&self, mut last: usize, through_or: bool) -> Option<usize> {
        for _ in 0..MAX_CHAIN_TOKENS {
            let at = self.after(last);
            let next = self.text(at + 1);
            let over = match self.text(at) {
                "" | "," | ";" | ":" | ")" | "]" | "}" => true,
                "?" if next == "." => false,
                "?" => true,
                "|" if next == "|" => !through_or,
                _ => self.is_over(at, last),
            };
            if over {
                return Some(last);
            }
            last = if self.opens(at) {
                match self.pair(at) {
                    Some(close) => close,
                    None => return Some(last),
                }
            } else {
                at
            };
        }
        None
    }

    /// First token of the `&&` chain that leads up to `first`, or of everything joined by `||`.
    fn chain_first(&self, mut first: usize, through_or: bool) -> Option<usize> {
        for _ in 0..MAX_CHAIN_TOKENS {
            let Some(at) = self.before(first) else {
                return Some(first);
            };
            let earlier = at.checked_sub(1).map_or("", |at| self.text(at));
            let over = match self.text(at) {
                "," | ";" | ":" | "(" | "[" | "{" => true,
                "?" => self.text(at + 1) != ".",
                "|" if earlier == "|" => !through_or,
                "=" => !matches!(earlier, "=" | "!" | "<" | ">") && self.text(at + 1) != "=",
                ">" => earlier == "=",
                "return" | "case" | "throw" | "else" | "do" | "default" | "yield" => true,
                text if text.ends_with("${") => true,
                _ => self.is_next_line(at, first) && self.is_word(first) && self.is_operand_end(at),
            };
            if over {
                return Some(first);
            }
            first = if self.closes(at) {
                match self.pair(at) {
                    Some(open) => open,
                    None => return Some(first),
                }
            } else {
                at
            };
        }
        None
    }

    /// Number of operands that `||` joins between two tokens.
    fn operands(&self, (first, last): (usize, usize)) -> usize {
        let mut count = 1;
        let mut at = first;
        while at < last {
            if self.opens(at) {
                at = self.pair(at).unwrap_or(last);
            } else if self.text(at) == "|" && self.text(at + 1) == "|" {
                count += 1;
                at += 1;
            }
            at = self.after(at);
        }
        count
    }

    /// The bytes in which the test has the result `when`.
    fn reach(&self, test: &Test, mut when: bool) -> Reach {
        let mut reach = Reach::default();
        let (mut first, mut last, mut closed) = (test.first, test.last, test.closed);
        let mut whole = true;
        loop {
            while closed && let Some(bang) = self.before(first).filter(|&at| self.text(at) == "!") {
                first = bang;
                when = !when;
                whole = false;
            }
            let (Some(before), Some(behind)) = (self.joint_before(first), self.joint_behind(last))
            else {
                return reach;
            };
            let joined = |joint: Joint| before == joint || behind == joint;
            if joined(Joint::And) || joined(Joint::Or) {
                let through_or = !joined(Joint::And);
                let (Some(start), Some(end)) = (
                    self.chain_first(first, through_or),
                    self.chain_last(last, through_or),
                ) else {
                    return reach;
                };
                // `a && b` is true only if both are, `a || b` false only if both are.
                if when == through_or {
                    if through_or && whole {
                        reach.alternatives = Some((start, end));
                    }
                    return reach;
                }
                if end > last {
                    reach.ranges.push((self.end(last), self.end(end)));
                }
                (first, last, closed, whole) = (start, end, false, false);
                continue;
            }
            if behind == Joint::Question {
                reach.ranges.extend(self.arm(self.after(last), when));
                return reach;
            }
            let Some(open) = self.before(first).filter(|&open| {
                self.text(open) == "(" && self.pair(open) == Some(self.after(last))
            }) else {
                // `assert(x instanceof Disk, "text")`
                reach.ranges.extend(self.assertion(first, when));
                return reach;
            };
            let close = self.after(last);
            let head = self.before(open);
            match head.map_or("", |at| self.text(at)) {
                "if" => {
                    self.branches(head.unwrap_or(open), close, when, &mut reach.ranges);
                    return reach;
                }
                "while" => {
                    let loops = head
                        .and_then(|at| self.before(at))
                        .filter(|&at| self.text(at) == "}")
                        .and_then(|close| self.before(self.pair(close)?))
                        .is_none_or(|word| self.text(word) != "do");
                    if when && loops {
                        let body = self.statement_last(self.after(close));
                        reach.ranges.push((self.end(close), self.end(body)));
                    }
                    return reach;
                }
                "return" | "throw" | "case" | "await" | "typeof" | "void" => {}
                _ if head
                    .is_some_and(|at| self.is_operand_end(at) && !self.is_next_line(at, open)) =>
                {
                    reach.ranges.extend(self.assertion(first, when));
                    return reach;
                }
                _ => {}
            }
            (first, last, closed) = (open, close, true);
        }
    }

    /// The rest of the block behind `assert(test)`, whose first argument starts at `first`.
    fn assertion(&self, first: usize, when: bool) -> Option<(usize, usize)> {
        let open = self
            .before(first)
            .filter(|&at| when && self.text(at) == "(")?;
        let callee = self.before(open)?;
        let start = self.chain_start(callee)?;
        matches!(self.text(start), "assert" | "invariant")
            .then(|| self.rest(start, self.pair(open)?))
            .flatten()
    }

    /// `a ? b : c` at its question mark: `b` where the test holds, else `c`.
    fn arm(&self, question: usize, when: bool) -> Option<(usize, usize)> {
        let mut depth = 0_usize;
        let mut last = question;
        let colon = loop {
            let at = self.after(last);
            match self.text(at) {
                "" | ")" | "]" | "}" | ";" => return None,
                "?" if !matches!(self.text(at + 1), "?" | ".") && self.text(at - 1) != "?" => {
                    depth += 1;
                }
                ":" if depth == 0 => break at,
                ":" => depth -= 1,
                _ => {}
            }
            last = if self.opens(at) { self.pair(at)? } else { at };
        };
        if when {
            return Some((self.end(question), self.end(last)));
        }
        let mut last = colon;
        let mut depth = 0_usize;
        for _ in 0..MAX_ARMS {
            let end = self.chain_last(last, true)?;
            let next = self.after(end);
            match self.text(next) {
                "?" => {
                    depth += usize::from(self.text(next + 1) != "?");
                    last = if self.text(next + 1) == "?" {
                        next + 1
                    } else {
                        next
                    };
                }
                ":" if depth > 0 => {
                    depth -= 1;
                    last = next;
                }
                _ => return (end > colon).then(|| (self.end(colon), self.end(end))),
            }
        }
        None
    }

    /// The branch of the `if` at `head` that has the result `when`, and what follows if the other
    /// one leaves the block.
    fn branches(&self, head: usize, close: usize, when: bool, ranges: &mut Vec<(usize, usize)>) {
        let body = self.after(close);
        let body_last = self.statement_last(body);
        let other = Some(self.after(body_last)).filter(|&at| self.text(at) == "else");
        if when {
            ranges.push((self.end(close), self.end(body_last)));
            return;
        }
        if self.leaves(body, body_last) && self.is_direct(head) {
            let from = other.unwrap_or_else(|| self.after(body_last));
            ranges.push((self.end(body_last), self.block_end(from)));
        } else if let Some(other) = other {
            let last = self.statement_last(self.after(other));
            ranges.push((self.end(other), self.end(last)));
        }
    }

    /// Last token of the statement that starts at `at`; of a very long `else if` chain the last
    /// of an earlier branch.
    fn statement_last(&self, mut at: usize) -> usize {
        // `if`s whose `else` can still come.
        let mut open = 0_usize;
        let mut last = at;
        for _ in 0..MAX_CHAIN_TOKENS {
            let word = self.text(at);
            if matches!(word, "if" | "for" | "while") {
                let mut paren = self.after(at);
                if word == "for" && self.text(paren) == "await" {
                    paren = self.after(paren);
                }
                if let Some(close) = self.pair(paren).filter(|_| self.text(paren) == "(") {
                    open += usize::from(word == "if");
                    at = self.after(close);
                    last = close;
                    continue;
                }
            }
            last = match self.pair(at).filter(|_| word == "{") {
                Some(close) => close,
                None => self.plain_last(at),
            };
            let other = self.after(last);
            if open == 0 || self.text(other) != "else" {
                break;
            }
            open -= 1;
            at = self.after(other);
        }
        last
    }

    /// Last token of a statement without a body of its own.
    fn plain_last(&self, at: usize) -> usize {
        let mut last = at;
        loop {
            if self.text(last) == ";" {
                return last;
            }
            if self.opens(last) {
                match self.pair(last) {
                    Some(close) => last = close,
                    None => return last,
                }
            }
            let next = self.after(last);
            if matches!(self.text(next), "" | ")" | "]" | "}" | "else")
                || self.text(next) != ";" && self.is_over(next, last)
            {
                return last;
            }
            last = next;
        }
    }

    /// Whether the statement between two tokens leaves the block around it.
    fn leaves(&self, first: usize, last: usize) -> bool {
        if self.text(first) != "{" {
            return matches!(self.text(first), "return" | "throw" | "continue" | "break");
        }
        self.last_leaves(self.after(first), last)
    }

    /// Whether the last of the statements from `at` up to `end` leaves the block.
    fn last_leaves(&self, mut at: usize, end: usize) -> bool {
        let mut leaves = false;
        while at < end {
            let last = self.statement_last(at);
            if self.text(at) != ";" {
                leaves = self.leaves(at, last);
            }
            at = self.after(last);
        }
        leaves
    }

    /// `switch (x.kind) { case "disk": .. }`
    fn cases(&self, at: usize, found: &mut Vec<Guard>) {
        let open = self.after(at);
        let read = || {
            let close = self.pair(open).filter(|_| self.text(open) == "(")?;
            let first = self.after(open);
            let key = self.chain_end(first)?;
            let name = (first, self.owner(key)?);
            let block = self.after(close);
            let end = self.pair(block).filter(|_| self.text(block) == "{")?;
            (self.after(key) == close).then_some((name, self.text(key), block, end))
        };
        let Some((name, key, block, end)) = read() else {
            return;
        };
        let mut known: Vec<String> = Vec::new();
        // The literals that lead into the clause at hand; `None` if one of them is not known.
        let mut entering: Option<Vec<String>> = Some(Vec::new());
        let mut at = self.after(block);
        while at < end {
            let fallback = self.text(at) == "default";
            let colon = if fallback {
                self.after(at)
            } else {
                let value = self.after(at);
                match self.literal(value) {
                    Some((literal, last)) if self.text(self.after(last)) == ":" => {
                        known.push(literal.clone());
                        if let Some(entering) = &mut entering {
                            entering.push(literal);
                        }
                        self.after(last)
                    }
                    _ => {
                        entering = None;
                        self.chain_last(value, true).map_or(end, |last| last + 1)
                    }
                }
            };
            if self.text(colon) != ":" {
                return;
            }
            let first = self.after(colon);
            let mut next = first;
            let mut leaves = false;
            while next < end && !matches!(self.text(next), "case" | "default") {
                let last = self.statement_last(next);
                if self.text(next) != ";" {
                    leaves = self.leaves(next, last);
                }
                next = self.after(last);
            }
            let few = |literals: &[String]| (1..=MAX_LITERALS).contains(&literals.len());
            let (sign, literals) = match &entering {
                Some(entering) if entering.is_empty() && fallback && few(&known) => {
                    ("!", known.join("|"))
                }
                Some(entering) if !fallback && few(entering) => ("", entering.join("|")),
                _ => ("", String::new()),
            };
            if next > first && !literals.is_empty() {
                let test = Test {
                    name,
                    proves: format!("{sign}eq {key} {literals}"),
                    first,
                    last: first,
                    closed: false,
                };
                let range = (self.end(colon), self.start(next));
                self.report(&test, &[range], true, found);
            }
            if fallback {
                entering = None;
            }
            if leaves {
                entering = Some(Vec::new());
            }
            at = next;
        }
    }

    /// One guard per range in which code can use what the test proves.
    fn report(&self, test: &Test, ranges: &[(usize, usize)], when: bool, found: &mut Vec<Guard>) {
        let name = self.name(test.name);
        let position = self.start(test.name.0);
        let class = test.proves.strip_prefix("of ").filter(|_| when);
        let class = class.filter(|class| !class.contains(" || "));
        for &(start, end) in ranges {
            let used = || self.reader.typed && self.is_used(&name, start, end);
            if start >= end || class.is_none() && !used() {
                continue;
            }
            let type_name = match class {
                Some(class) => class.to_owned(),
                None => {
                    let proves = &test.proves;
                    let (sign, proves) = match (when, proves.strip_prefix('!')) {
                        (true, None) => ("", proves.as_str()),
                        (false, Some(rest)) => ("", rest),
                        (false, None) => ("!", proves.as_str()),
                        (true, Some(rest)) => ("!", rest),
                    };
                    format!("{NARROWED_PREFIX}{sign}{proves}")
                }
            };
            found.push(Guard {
                name: name.clone(),
                type_name,
                position,
                line: self.reader.tokens[test.name.0].line,
                start,
                end,
            });
        }
    }

    /// Whether a member of the name is read, or its value passed on, between two bytes.
    fn is_used(&self, name: &str, start: usize, end: usize) -> bool {
        let end = end.min(start.saturating_add(MAX_GUARDED_BYTES));
        let bytes = self.reader.source.as_bytes();
        let Some(text) = bytes.get(start..end) else {
            return false;
        };
        let (head, rest) = match name.split_once('.') {
            Some((head, rest)) => (head, Some(rest)),
            None => (name, None),
        };
        let word = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | 128..);
        memchr::memmem::find_iter(text, head.as_bytes()).any(|at| {
            let behind = &text[at + head.len()..];
            if at > 0 && word(text[at - 1]) {
                return false;
            }
            match behind.first() {
                Some(b'.' | b'?' | b'!' | b'[') => {
                    rest.is_none_or(|rest| memchr::memmem::find(behind, rest.as_bytes()).is_some())
                }
                Some(b';' | b'\n' | b' ' | b'\r') => {
                    rest.is_none() && text[..at].trim_ascii_end().ends_with(b"=")
                }
                _ => false,
            }
        })
    }
}
