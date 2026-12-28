//! Conditions of the C preprocessor, for a reader that never expands a macro.
//!
//! The rule: a condition whose branches each hold whole declarations, statements, members or list
//! elements counts with all its branches, like in the grammar. Any other condition cuts through
//! something, and only one branch of it is read, so that what is read is the text of one build:
//! the first branch that can hold, given what the earlier cut conditions of the file took for true.
//! A condition with a single branch keeps it. Nothing is ever put together from two branches of a
//! cut condition, and no text is made up; what the other branches say is left out. So is the rest of
//! a branch that no choice makes readable, like C++ in a header of C.

use super::c_tokens::is_word_byte;
use super::lexer::{Tok, Token};
use crate::domain::hash::FastMap;
use std::ops::Range;

/// The branches of a condition that are read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Taken {
    All,
    Only(usize),
    Nothing,
}

pub struct Condition {
    /// The token of `#if`.
    pub start: usize,
    pub branches: usize,
    pub taken: Taken,
    /// `#if 0` without another branch: often a text and no code.
    pub dead: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The condition begins in front of the token.
    Opens,
    Turns,
    Closes,
}

/// A line of a condition that counts with all its branches.
#[derive(Clone, Copy)]
pub struct Event {
    pub token: usize,
    pub condition: usize,
    pub mark: Mark,
}

pub struct Plan {
    /// By the order of their `#if`.
    pub conditions: Vec<Condition>,
    pub events: Vec<Event>,
    /// Tokens that are left out, in order and apart from each other.
    pub dropped: Vec<Range<usize>>,
}

struct Branch {
    key: Option<(String, bool)>,
    /// `#if 0`, `#if 1`
    value: Option<bool>,
    tokens: Range<usize>,
    /// The brackets that are open at its end.
    stack: Vec<u8>,
    balanced: bool,
}

struct Open {
    condition: usize,
    start: usize,
    stack: Vec<u8>,
    /// The fewest brackets that were open since the branch began.
    low: usize,
    branches: Vec<Branch>,
    marks: Vec<usize>,
}

/// Word and rest of a preprocessor line.
pub fn directive(line: &str) -> (&str, &str) {
    let line = line.strip_prefix('#').unwrap_or(line).trim_start();
    let end = line
        .bytes()
        .position(|byte| !is_word_byte(byte))
        .unwrap_or(line.len());
    line.split_at(end)
}

/// The text of a line without comments and joined line breaks.
fn plain(rest: &str) -> String {
    let mut out = String::with_capacity(rest.len());
    let mut rest = rest;
    while let Some(at) = rest.find(['/', '\\']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with("//") {
            rest = "";
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, behind)| behind);
            out.push(' ');
        } else {
            out.push(if rest.starts_with('/') { '/' } else { ' ' });
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// What a condition asks for: a name or a text, and whether it has to hold.
fn asked(word: &str, rest: &str) -> (Option<(String, bool)>, Option<bool>) {
    let text = plain(rest);
    let name = |text: &str| {
        let name = text.split_whitespace().next().unwrap_or_default();
        (!name.is_empty()).then(|| name.to_owned())
    };
    match word {
        "ifdef" | "elifdef" => (name(&text).map(|name| (name, true)), None),
        "ifndef" | "elifndef" => (name(&text).map(|name| (name, false)), None),
        "if" | "elif" => {
            let mut holds = true;
            let mut text = text.as_str();
            loop {
                let bare = text.trim();
                let bare = bare
                    .strip_prefix('(')
                    .and_then(|inner| inner.strip_suffix(')'))
                    .filter(|inner| !inner.contains(['(', ')']) || inner.starts_with("defined"))
                    .filter(|inner| inner.matches('(').count() == inner.matches(')').count())
                    .unwrap_or(bare);
                match bare.strip_prefix('!') {
                    Some(inner) if !inner.contains(['&', '|', '=', '<', '>', '?']) => {
                        holds = !holds;
                        text = inner;
                    }
                    _ if bare.len() < text.len() => text = bare,
                    _ => break,
                }
            }
            match text {
                "0" => return (None, Some(!holds)),
                "1" => return (None, Some(holds)),
                _ => {}
            }
            let defined = text.strip_prefix("defined").map(str::trim).map(|name| {
                name.strip_prefix('(')
                    .and_then(|name| name.strip_suffix(')'))
                    .unwrap_or(name)
                    .trim()
            });
            let key = match defined {
                Some(name) if !name.is_empty() && name.bytes().all(is_word_byte) => name.to_owned(),
                // Another condition is the same one only when it is written alike.
                _ => text.split_whitespace().collect::<Vec<_>>().join(" ") + "?",
            };
            (Some((key, holds)), None)
        }
        _ => (None, None),
    }
}

/// Where a condition stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Border {
    /// Behind a whole declaration or statement.
    Item,
    /// Behind a comma in braces.
    Element,
    /// Behind an opening brace.
    Either,
    Inside,
}

struct Reader<'a> {
    src: &'a str,
    toks: &'a [Token],
    objc: bool,
}

impl<'a> Reader<'a> {
    fn text(&self, index: usize) -> &'a str {
        self.toks.get(index).map_or("", |token| {
            self.src
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default()
        })
    }

    fn is_code(&self, index: usize) -> bool {
        !matches!(
            self.toks[index].kind,
            Tok::LineComment | Tok::BlockComment | Tok::Regex
        )
    }

    fn before(&self, index: usize) -> Option<usize> {
        (0..index).rev().find(|&at| self.is_code(at))
    }

    fn behind(&self, index: usize) -> Option<usize> {
        (index + 1..self.toks.len()).find(|&at| self.is_code(at))
    }

    fn is_word(&self, index: usize) -> bool {
        self.toks[index].kind == Tok::Word
    }

    /// `@end`, `@optional`, `@private`: whole items of an Objective-C class.
    fn is_object_mark(&self, index: usize) -> bool {
        matches!(
            self.text(index),
            "@end" | "@optional" | "@required" | "@public" | "@protected" | "@private" | "@package"
        )
    }

    /// Whether the token ends the head of a class: `@interface Row : Base <Saving>`.
    fn ends_object_head(&self, last: usize) -> bool {
        let mut at = last;
        for _ in 0..64 {
            let Some(before) = self.before(at) else {
                return false;
            };
            match self.text(before) {
                "@interface" | "@implementation" | "@protocol" => return true,
                ";" | "{" | "}" => return false,
                text if text.starts_with('@') => return false,
                _ => at = before,
            }
        }
        false
    }

    /// Whether every class that opens in the branch ends in it, and no other one.
    fn holds_objects(&self, branch: &Branch) -> bool {
        let mut open = 0usize;
        for at in branch.tokens.clone().filter(|&at| self.is_word(at)) {
            match self.text(at) {
                "@interface" | "@implementation" => open += 1,
                // `@protocol Row;` and `@protocol(Row)` open nothing.
                "@protocol" => {
                    let next = self.behind(at).and_then(|name| self.behind(name));
                    let named = self.behind(at).is_some_and(|name| self.is_word(name));
                    let ends = next.is_some_and(|next| matches!(self.text(next), ";" | ","));
                    open += usize::from(named && !ends);
                }
                "@end" if open == 0 => return false,
                "@end" => open -= 1,
                _ => {}
            }
        }
        open == 0
    }

    /// Whether the parenthesis at `close` ends a macro call that stands as a statement.
    fn closes_macro(&self, close: usize) -> bool {
        let mut depth = 0usize;
        let mut at = close;
        for _ in 0..512 {
            match self.text(at) {
                ")" => depth += 1,
                "(" => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth == 0 {
                break;
            }
            let Some(before) = self.before(at) else {
                return false;
            };
            at = before;
        }
        let Some(name) = self.before(at).filter(|_| depth == 0) else {
            return false;
        };
        let control = matches!(self.text(name), "if" | "for" | "while" | "switch" | "catch");
        self.is_word(name)
            && !control
            && self.before(name).is_none_or(|before| {
                matches!(self.text(before), ";" | "{" | "}")
                    || self.objc && self.starts_member(before)
            })
    }

    /// Whether a member of a class can follow the token.
    fn starts_member(&self, before: usize) -> bool {
        self.is_object_mark(before) || self.ends_object_head(before)
    }

    /// Whether the colon at `colon` ends a label.
    fn closes_label(&self, colon: usize) -> bool {
        let mut at = colon;
        for length in 0..64 {
            let Some(before) = self.before(at) else {
                return length == 1;
            };
            if matches!(self.text(before), ";" | "{" | "}" | ":") {
                let first = self.text(at);
                return length == 1 && self.is_word(at) || matches!(first, "case" | "default");
            }
            at = before;
        }
        false
    }

    fn border(&self, start: usize, inner: Option<&u8>) -> Border {
        if matches!(inner, Some(b'(' | b'[')) {
            return Border::Inside;
        }
        let Some(before) = self.before(start) else {
            return Border::Item;
        };
        match self.text(before) {
            ";" | "}" => Border::Item,
            "{" => Border::Either,
            "," if inner == Some(&b'{') => Border::Element,
            ":" if self.closes_label(before) => Border::Item,
            ")" if self.closes_macro(before) => Border::Item,
            _ if self.objc && self.starts_member(before) => Border::Item,
            _ => Border::Inside,
        }
    }

    /// First and last token of code in a branch.
    fn ends(&self, branch: &Branch) -> Option<(usize, usize)> {
        let mut code = branch.tokens.clone().filter(|&at| self.is_code(at));
        let first = code.next()?;
        Some((first, code.next_back().unwrap_or(first)))
    }

    /// Whether the last token of a branch ends a declaration or statement.
    fn ends_item(&self, last: usize) -> bool {
        match self.text(last) {
            ";" | "}" => true,
            ":" => self.closes_label(last),
            ")" => self.closes_macro(last),
            _ => self.objc && self.is_object_mark(last),
        }
    }

    /// Whether every branch holds whole declarations, statements or elements.
    fn is_whole(&self, open: &Open, close: usize) -> bool {
        let border = self.border(open.start, open.stack.last());
        let next = self.behind(close).map_or("", |next| self.text(next));
        if border == Border::Inside || next == "else" {
            return false;
        }
        let begins = |first: usize| {
            self.toks[first].kind != Tok::Punct && self.text(first) != "else"
                || matches!(
                    self.text(first),
                    "{" | "[" | "(" | "*" | "&" | "." | "~" | "::" | ";" | "++" | "--" | "-" | "!"
                )
                // `+ (Row *)make;`, `@{ .. }`
                || self.objc && matches!(self.text(first), "+" | "@" | "^")
        };
        let all = |fits: &dyn Fn(usize) -> bool| {
            open.branches.iter().all(|branch| {
                branch.balanced
                    && (!self.objc || self.holds_objects(branch))
                    && self
                        .ends(branch)
                        .is_none_or(|(first, last)| begins(first) && fits(last))
            })
        };
        let items = border != Border::Element && all(&|last| self.ends_item(last));
        let element = |last: usize| next == "}" || self.text(last) == ",";
        items || border != Border::Item && open.stack.last() == Some(&b'{') && all(&element)
    }
}

/// Decides for every condition which branches are read. `forced` overrules it by the order of the
/// conditions, and `skipped` holds tokens to leave out in any case. `None` when `#if` and `#endif` do not pair.
pub fn plan(
    src: &str,
    toks: &[Token],
    forced: &FastMap<usize, Taken>,
    skipped: &[Range<usize>],
    cpp: bool,
    objc: bool,
) -> Option<Plan> {
    let reader = Reader { src, toks, objc };
    let mut conditions: Vec<Condition> = Vec::new();
    let mut events: Vec<Event> = Vec::new();
    let mut dropped: Vec<Range<usize>> = skipped.to_vec();
    let mut open: Vec<Open> = Vec::new();
    let mut stack: Vec<u8> = Vec::new();
    // What the cut conditions so far took for true.
    let mut truths: FastMap<String, bool> = FastMap::default();
    truths.insert("__cplusplus".to_owned(), cpp);
    for (index, token) in toks.iter().enumerate() {
        if token.kind == Tok::Punct {
            let sign = src.as_bytes()[token.start as usize];
            match sign {
                b'(' | b'[' | b'{' => stack.push(sign),
                b')' | b']' if stack.last() == Some(&if sign == b')' { b'(' } else { b'[' }) => {
                    stack.pop();
                }
                b'}' => {
                    // A brace also closes what a cut text left open in it.
                    let brace = stack.iter().rposition(|&sign| sign == b'{');
                    stack.truncate(brace.unwrap_or(0));
                    if brace.is_none()
                        && let Some(open) = open.last_mut()
                    {
                        open.low = 0;
                        // No bracket was open: the branch closes one of its surroundings.
                        if open.stack.is_empty() {
                            open.stack.push(b'?');
                        }
                    }
                }
                _ => continue,
            }
            if let Some(open) = open.last_mut() {
                open.low = open.low.min(stack.len());
            }
            continue;
        }
        if token.kind != Tok::Regex {
            continue;
        }
        let (word, rest) = directive(reader.text(index));
        let branch = |index: usize| {
            let (key, value) = asked(word, rest);
            Branch {
                key,
                value,
                tokens: index + 1..index + 1,
                stack: Vec::new(),
                balanced: false,
            }
        };
        match word {
            "if" | "ifdef" | "ifndef" => {
                conditions.push(Condition {
                    start: index,
                    branches: 0,
                    taken: Taken::All,
                    dead: false,
                });
                open.push(Open {
                    condition: conditions.len() - 1,
                    start: index,
                    stack: stack.clone(),
                    low: stack.len(),
                    branches: vec![branch(index)],
                    marks: vec![index],
                });
            }
            "elif" | "elifdef" | "elifndef" | "else" | "endif" => {
                let current = open.last_mut()?;
                let length = current.stack.len();
                if let Some(ended) = current.branches.last_mut() {
                    ended.tokens.end = index;
                    ended.balanced = current.low >= length && stack.len() == length;
                    ended.stack = std::mem::take(&mut stack);
                }
                current.marks.push(index);
                if word != "endif" {
                    stack = current.stack.clone();
                    stack.retain(|&sign| sign != b'?');
                    current.low = length;
                    current.branches.push(branch(index));
                    continue;
                }
                let mut closed = open.pop()?;
                let taken = match forced.get(&closed.condition) {
                    Some(&taken) => taken,
                    None => decide(&reader, &closed, index, &mut truths),
                };
                let condition = &mut conditions[closed.condition];
                condition.branches = closed.branches.len();
                condition.dead =
                    matches!(closed.branches.as_slice(), [only] if only.value == Some(false));
                condition.taken = taken;
                let kept = match taken {
                    Taken::All if closed.branches.len() == 1 => Some(0),
                    Taken::Only(kept) => Some(kept),
                    Taken::All | Taken::Nothing => None,
                };
                if taken == Taken::All {
                    let last = closed.marks.len() - 1;
                    events.extend(closed.marks.iter().enumerate().map(|(at, &token)| Event {
                        token,
                        condition: closed.condition,
                        mark: match at {
                            0 => Mark::Opens,
                            _ if at == last => Mark::Closes,
                            _ => Mark::Turns,
                        },
                    }));
                } else {
                    let left_out = closed
                        .branches
                        .iter()
                        .enumerate()
                        .filter(|&(at, _)| Some(at) != kept);
                    dropped.extend(left_out.map(|(_, branch)| branch.tokens.clone()));
                }
                stack = match kept.and_then(|kept| closed.branches.get_mut(kept)) {
                    Some(branch) => std::mem::take(&mut branch.stack),
                    None => closed.stack,
                };
                stack.retain(|&sign| sign != b'?');
                if let Some(around) = open.last_mut() {
                    around.low = around.low.min(stack.len());
                }
            }
            _ => {}
        }
    }
    if !open.is_empty() {
        return None;
    }
    // A range inside another one belongs to a condition in a branch that is left out.
    dropped.retain(|range| !range.is_empty());
    dropped.sort_by_key(|range| (range.start, usize::MAX - range.end));
    dropped.dedup_by(|inner, outer| inner.end <= outer.end);
    events.sort_by_key(|event| event.token);
    events.retain(|event| !is_dropped(&dropped, event.token));
    Some(Plan {
        conditions,
        events,
        dropped,
    })
}

pub fn is_dropped(dropped: &[Range<usize>], token: usize) -> bool {
    let next = dropped.partition_point(|range| range.end <= token);
    dropped
        .get(next)
        .is_some_and(|range| range.contains(&token))
}

fn decide(reader: &Reader, open: &Open, close: usize, truths: &mut FastMap<String, bool>) -> Taken {
    if let [branch] = open.branches.as_slice()
        && branch.value.is_none()
    {
        // One branch stays, unless it belongs to the other side of an earlier one:
        // `#ifdef A int f(int a) { #endif #ifndef A int f(void) { #endif`.
        let ends = reader.ends(branch);
        let whole = branch.balanced
            && (ends.is_none_or(|(_, last)| reader.ends_item(last))
                || reader.border(open.start, open.stack.last()) == Border::Inside);
        if let Some((name, holds)) = branch.key.as_ref().filter(|_| !whole) {
            if truths.get(name) == Some(&!holds) {
                return Taken::Nothing;
            }
            truths.insert(name.clone(), *holds);
        }
        return Taken::All;
    }
    if reader.is_whole(open, close) {
        return Taken::All;
    }
    for (at, branch) in open.branches.iter().enumerate() {
        match (&branch.key, branch.value) {
            (_, Some(false)) => {}
            (Some((name, holds)), None) => match truths.get(name) {
                Some(truth) if truth != holds => {}
                _ => {
                    truths.insert(name.clone(), *holds);
                    return Taken::Only(at);
                }
            },
            // `#if 1` and `#else`
            _ => return Taken::Only(at),
        }
    }
    Taken::Nothing
}

/// A name that a condition reads: its bytes, and the number of arguments of a call.
pub struct Use {
    pub bytes: Range<usize>,
    pub arguments: Option<usize>,
}

/// What the expression of `#if` reads.
pub struct Asked {
    pub uses: Vec<Use>,
    /// The grammar does not know the form.
    pub beyond: bool,
}

struct Expression<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    offset: usize,
    asked: Asked,
}

/// Reads the expression `text`, which starts at `offset` in the file. `None` when it is none.
pub fn expression(text: &str, offset: usize, cpp: bool) -> Option<Asked> {
    let source = super::c_tokens::read(text.as_bytes(), cpp, false);
    let mut reader = Expression {
        src: text,
        toks: source
            .tokens
            .into_iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .collect(),
        pos: 0,
        offset,
        asked: Asked {
            uses: Vec::new(),
            beyond: source.beyond,
        },
    };
    if reader.toks.iter().any(|token| token.bad) {
        return None;
    }
    reader.whole(0)?;
    (reader.pos == reader.toks.len()).then_some(reader.asked)
}

impl<'a> Expression<'a> {
    fn text(&self, index: usize) -> &'a str {
        self.toks.get(index).map_or("", |token| {
            self.src
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default()
        })
    }

    fn eat(&mut self, text: &str) -> Option<()> {
        (self.text(self.pos) == text).then(|| self.pos += 1)
    }

    fn note(&mut self, index: usize, arguments: Option<usize>) {
        let token = self.toks[index];
        self.asked.uses.push(Use {
            bytes: self.offset + token.start as usize..self.offset + token.end as usize,
            arguments,
        });
    }

    /// `a`, `a ? b : c` or `a, b`; the token of a lone name.
    fn whole(&mut self, depth: usize) -> Option<Option<usize>> {
        let mut value = self.binary(1, depth)?;
        loop {
            if self.eat("?").is_some() {
                self.whole(depth + 1)?;
                self.eat(":")?;
                self.whole(depth + 1)?;
            } else if self.eat(",").is_some() {
                self.binary(1, depth)?;
            } else {
                return Some(value);
            }
            self.asked.beyond = true;
            value = None;
        }
    }

    /// Tokens and level of the operator that comes next.
    fn operator(&mut self) -> Option<(usize, u8)> {
        let glued = |index: usize| {
            self.toks.get(index).map(|token| token.start)
                == self.toks.get(index - 1).map(|token| token.end)
        };
        let level = match self.text(self.pos) {
            "||" => 1,
            "&&" => 2,
            "|" => 3,
            "^" => 4,
            "&" => 5,
            "==" | "!=" => 6,
            "<" | "<=" => 7,
            ">" => {
                return match self.text(self.pos + 1) {
                    ">" if glued(self.pos + 1) => Some((2, 9)),
                    "=" if glued(self.pos + 1) => Some((2, 7)),
                    _ => Some((1, 7)),
                };
            }
            "<<" => 9,
            "+" | "-" => 10,
            "*" | "/" | "%" => 11,
            word @ ("or" | "and" | "bitor" | "xor" | "bitand" | "not_eq") => {
                self.asked.beyond = true;
                match word {
                    "or" => 1,
                    "and" => 2,
                    "bitor" => 3,
                    "xor" => 4,
                    "bitand" => 5,
                    _ => 6,
                }
            }
            _ => return None,
        };
        Some((1, level))
    }

    fn binary(&mut self, level: u8, depth: usize) -> Option<Option<usize>> {
        let mut left = self.operand(depth)?;
        while let Some((length, own)) = self.operator() {
            if own < level {
                break;
            }
            self.pos += length;
            let right = self.binary(own + 1, depth + 1)?;
            for name in left.into_iter().chain(right) {
                self.note(name, None);
            }
            left = None;
        }
        Some(left)
    }

    /// The number of values between the parentheses here.
    fn arguments(&mut self, depth: usize) -> Option<usize> {
        self.eat("(")?;
        let mut count = 0;
        while self.eat(")").is_none() {
            if count > 0 {
                self.eat(",")?;
            }
            if let Some(name) = self.binary(1, depth + 1)? {
                self.note(name, None);
            }
            count += 1;
        }
        Some(count)
    }

    /// Moves behind the parentheses here, whatever they hold.
    fn skip_brackets(&mut self) -> Option<()> {
        let mut open = 0usize;
        loop {
            match self.text(self.pos) {
                "" => return None,
                "(" => open += 1,
                ")" => open -= 1,
                _ => {}
            }
            self.pos += 1;
            if open == 0 {
                return Some(());
            }
        }
    }

    fn operand(&mut self, depth: usize) -> Option<Option<usize>> {
        if depth > 200 {
            return None;
        }
        let index = self.pos;
        let token = *self.toks.get(index)?;
        self.pos += 1;
        match (token.kind, self.text(index)) {
            (Tok::Number | Tok::Rune, _) => {}
            (Tok::Punct, "(") => {
                self.whole(depth + 1)?;
                self.eat(")")?;
            }
            (Tok::Punct, "!" | "~" | "-" | "+") => {
                self.operand(depth + 1)?;
            }
            (Tok::Word, "not" | "compl") => {
                self.asked.beyond = true;
                self.operand(depth + 1)?;
            }
            (Tok::Word, "defined") => {
                let bracket = self.eat("(").is_some();
                self.toks
                    .get(self.pos)
                    .filter(|token| token.kind == Tok::Word)?;
                self.pos += 1;
                if bracket {
                    self.eat(")")?;
                }
            }
            (Tok::Word, word) if self.text(self.pos) == "(" => {
                if word.starts_with("__has_") || self.text(self.pos + 1) == "<" {
                    // `__has_include(<a.h>)`, `__has_attribute(gnu::cold)`
                    self.asked.beyond = true;
                    self.skip_brackets()?;
                    return Some(None);
                }
                let open = self.pos;
                let noted = self.asked.uses.len();
                let count = self.arguments(depth);
                if count.is_none() {
                    // `HAVE_ATTRIBUTE(gnu::cold)`, `HAVE_OPT(.)`
                    self.asked.beyond = true;
                    self.asked.uses.truncate(noted);
                    self.pos = open;
                    self.skip_brackets()?;
                    return Some(None);
                }
                self.note(index, count);
            }
            (Tok::Word, _) => return Some(Some(index)),
            _ => return None,
        }
        Some(None)
    }
}
