//! Reads of constants and variables outside the positions that the grammar queries capture:
//! `case LIMIT:`, `table[LIMIT]`, `new int[LIMIT]`, `for (i in 0..LIMIT)`. One pass over the words
//! of a file serves both extraction paths. The resolver decides which constant a word names; this
//! pass keeps out every word that may be something else.

use super::code_tokens::{Reading, code_tokens};
use super::constant_reads::{Found, Reader, Role, is_constant_name};
use super::declared_parts;
use super::engine::Spans;
use super::fast::lexer::{Tok, Token};
use crate::domain::facts::Facts;
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;
use std::rc::Rc;

/// Words that stand in front of an expression; behind any other word a name is declared
/// (`int limit`, `val limit`).
const BEFORE_VALUE: &[&str] = &[
    "return",
    "case",
    "in",
    "until",
    "downTo",
    "step",
    "to",
    "by",
    "when",
    "if",
    "while",
    "else",
    "throw",
    "yield",
    "await",
    "try",
    "not",
    "and",
    "or",
    "xor",
    "is",
    "as",
    "match",
    "do",
    "print",
    "echo",
    "sizeof",
    "where",
    "guard",
    "with",
    "select",
    "ref",
    "out",
    "new",
    "assert",
    "instanceof",
    "delete",
    "co_return",
    "co_yield",
    "co_await",
];

/// Words in front of a declared name where a type never stands there.
const DECLARES: &[&str] = &[
    "val", "var", "let", "fun", "func", "def", "vararg", "object", "class", "inout",
];

/// Words that introduce a pattern of names: `val (a, b) = pair`.
const PATTERN: &[&str] = &["var", "val", "let", "def", "final", "auto"];

/// Longest declaration head or closure header that is read backwards.
const HEAD: usize = 64;

fn tokens_of(file_type: FileType, source: &[u8]) -> Option<Rc<Vec<Token>>> {
    let reading = match file_type {
        #[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
        FileType::C | FileType::Cpp => Reading::C,
        #[cfg(feature = "lang-kotlin")]
        FileType::Kotlin => Reading::Kotlin,
        #[cfg(feature = "lang-swift")]
        FileType::Swift => Reading::Swift,
        FileType::Php if memchr::memmem::find(source, b"<<<").is_some() => return None,
        #[cfg(feature = "lang-csharp")]
        FileType::CSharp => Reading::CSharp,
        FileType::Php | FileType::Java | FileType::Groovy | FileType::Scala => Reading::Plain,
        FileType::Dart => Reading::Dart,
        _ => return None,
    };
    Some(code_tokens(source, reading))
}

/// Appends a value reference for each read of a symbol and removes the captured
/// ones that name a local or a label.
pub(super) fn add(file_type: FileType, source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Some(tokens) = tokens_of(file_type, source) else {
        return;
    };
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    if tokens.iter().any(|token| token.bad) {
        return;
    }
    let tokens = if file_type == FileType::Php {
        Rc::new(php_code(text, tokens.to_vec()))
    } else {
        tokens
    };
    let mut words = Words {
        text,
        tokens: &tokens,
        file_type,
        bound: Vec::new(),
    };
    words.bound = words.patterns();
    declared_parts::type_all_names(&words, spans, facts);
    let parts = declared_parts::add(&words, spans, facts);
    let found = reads(&words, spans, facts);
    found.apply(facts);
    declared_parts::assign(&parts, facts);
}

fn reads(words: &Words<'_>, spans: &Spans, facts: &Facts) -> Found {
    let file_type = words.file_type;
    let mut reader = Reader::new(spans, facts);
    let import_lines: FastSet<u32> = facts.imports.iter().map(|import| import.line).collect();
    let mark = match file_type {
        FileType::CSharp => Some('{'),
        FileType::Dart | FileType::Groovy | FileType::Scala | FileType::Kotlin => Some('$'),
        _ => None,
    };
    let php = file_type == FileType::Php;
    let mut directive = 0;
    let mut enumerators = 0;
    for (index, token) in words.tokens.iter().enumerate() {
        let word = words.at(index);
        if token.kind == Tok::Punct && word == "#" && !words.continues(index) {
            directive = directive_end(words.text, token.start as usize);
        }
        if let Some(mark) = mark
            && matches!(token.kind, Tok::Str | Tok::RawStr | Tok::Rune)
        {
            if mark == '$' || words.before(index) == "$" {
                for (at, name) in inserted_names(word, mark) {
                    if reader.candidate(name) {
                        let start = token.start + at as u32;
                        reader.note(Role::Read, start, name, token.line);
                    }
                }
            }
            continue;
        }
        if let Some(owner) = words.owner(index)
            && (!matches!(owner, "this" | "self") || php || reader.candidate(word))
            && !import_lines.contains(&token.line)
            && reader.member(owner, word, token.start, token.line)
        {
            continue;
        }
        if file_type == FileType::Swift && word == "case" {
            enumerators = words.enumerators_end(index).max(enumerators);
        }
        // `0..limit` is one number to the lexer.
        if token.kind == Tok::Number
            && let Some((low, name)) = word.split_once("..")
            && reader.candidate(name)
        {
            let start = token.start + low.len() as u32 + 2;
            reader.note(Role::Read, start, name, token.line);
            continue;
        }
        if token.kind != Tok::Word
            || (token.start as usize) < directive
            || index < enumerators
            || import_lines.contains(&token.line)
            || !reader.matters(word)
        {
            continue;
        }
        reader.note(words.role(index), token.start, word, token.line);
    }
    reader.finish(true)
}

/// The tokens of a PHP file without `#` comments and without the text outside `<?php .. ?>`.
fn php_code(text: &str, tokens: Vec<Token>) -> Vec<Token> {
    let bytes = text.as_bytes();
    let pair = |token: &Token, wanted: &[u8]| bytes[token.start as usize..].starts_with(wanted);
    let mut outside = true;
    let mut comment = 0;
    tokens
        .into_iter()
        .filter(|token| {
            if outside {
                outside = !pair(token, b"<?");
                return false;
            }
            if token.line == comment && !pair(token, b"?>") {
                return false;
            }
            if token.kind == Tok::Punct && pair(token, b"#") && !pair(token, b"#[") {
                comment = token.line;
                return false;
            }
            outside = token.kind == Tok::Punct && pair(token, b"?>");
            !outside
        })
        .collect()
}

/// Names that a string inserts: `"$LIMIT"`, `"${LIMIT}"`, `$"{LIMIT}"` in C#.
fn inserted_names(literal: &str, mark: char) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    for (at, _) in literal.match_indices(mark) {
        let mut start = at + 1;
        if mark == '$' && literal[start..].starts_with('{') {
            start += 1;
        }
        let rest = &literal[start..];
        let length = rest
            .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        let escaped = literal[..at].ends_with(['\\', mark]);
        if length > 0 && !escaped && !rest[length..].starts_with(['(', '.']) {
            found.push((start, &rest[..length]));
        }
    }
    found
}

/// End of a preprocessor line with its continuations.
fn directive_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut at = start;
    while let Some(offset) = memchr::memchr(b'\n', &bytes[at..]) {
        let end = at + offset;
        let line = text[at..end].trim_end();
        at = end + 1;
        if !line.ends_with('\\') {
            return end;
        }
    }
    text.len()
}

pub(super) struct Words<'s> {
    pub(super) text: &'s str,
    pub(super) tokens: &'s [Token],
    pub(super) file_type: FileType,
    /// Token ranges whose plain names are declared: `(a, b) ->`, `val (a, b) =`; sorted.
    pub(super) bound: Vec<(usize, usize)>,
}

impl<'s> Words<'s> {
    pub(super) fn at(&self, index: usize) -> &'s str {
        self.tokens.get(index).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    pub(super) fn before(&self, index: usize) -> &'s str {
        index.checked_sub(1).map_or("", |before| self.at(before))
    }

    /// Whether the token follows another one on its line.
    pub(super) fn continues(&self, index: usize) -> bool {
        index > 0 && self.tokens[index - 1].line == self.tokens[index].line
    }

    /// Whether two punctuation characters at `index` form this operator.
    pub(super) fn operator(&self, index: usize, operator: &str) -> bool {
        self.tokens.get(index).and_then(|token| {
            self.text
                .get(token.start as usize..token.start as usize + 2)
        }) == Some(operator)
    }

    fn arrow(&self, index: usize) -> bool {
        self.operator(index, "->") || self.operator(index, "=>")
    }

    pub(super) fn assigns(&self, index: usize) -> bool {
        self.at(index).starts_with('=') && !self.operator(index, "==") && !self.arrow(index)
    }

    fn patterns(&self) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        for index in 0..self.tokens.len() {
            match self.at(index) {
                "(" | "[" => open.push(index),
                ")" | "]" => {
                    if let Some(start) = open.pop()
                        && self.is_pattern(start, index)
                    {
                        found.push((start, index));
                    }
                }
                "case" => found.extend(self.case_pattern(index)),
                "in" if self.file_type == FileType::Swift => found.extend(self.header(index)),
                "-" if self.operator(index, "->") => found.extend(self.header(index)),
                _ => {}
            }
        }
        found.sort_unstable();
        // Nested patterns belong to the outer one.
        let mut end = 0;
        found.retain(|&(_, close)| {
            let outer = close > end;
            end = end.max(close);
            outer
        });
        found
    }

    /// Whether the brackets hold the names of a closure or of a destructured value.
    fn is_pattern(&self, open: usize, close: usize) -> bool {
        let before = self.before(open);
        let after = close + 1;
        if self.at(open) == "[" {
            return self.file_type == FileType::Cpp
                && (before == "auto" || (before == "&" && self.before(open - 1) == "auto"));
        }
        // `->` behind a call in C++ is a member, in Kotlin's `when` a branch.
        if self.arrow(after) {
            return !self.is_c() && !self.in_selection(after);
        }
        if self.operator(after, "<-") || self.at(after) == "in" {
            return true;
        }
        if self.at(after) == "{" && self.file_type == FileType::Dart {
            return matches!(before, "(" | "," | "=" | ":" | "return" | "catch");
        }
        (self.assigns(after) || self.at(after) == ":") && PATTERN.contains(&before)
    }

    /// The names that a branch binds: `case (a, b) =>` in Scala, `case let .pair(a, b):` in Swift.
    fn case_pattern(&self, case: usize) -> Option<(usize, usize)> {
        let binds = match self.file_type {
            FileType::Scala => true,
            FileType::Swift => matches!(self.at(case + 1), "let" | "var"),
            _ => false,
        };
        if !binds {
            return None;
        }
        let end = (case + 1..self.tokens.len()).take(HEAD).find(|&index| {
            self.arrow(index)
                || matches!(self.at(index), "if" | "where" | "class" | "object")
                || (self.file_type == FileType::Swift && matches!(self.at(index), ":" | "="))
        })?;
        Some((case, end))
    }

    /// The names of a closure without parentheses: `{ a, b ->`, `{ a, b in`.
    fn header(&self, arrow: usize) -> Option<(usize, usize)> {
        let start = (0..arrow).rev().take(HEAD).find(|&index| {
            self.tokens[index].kind != Tok::Word
                && !matches!(
                    self.at(index),
                    "," | ":" | "?" | "." | "<" | ">" | "(" | ")"
                )
        })?;
        (self.at(start) == "{" && !self.is_selection(start)).then_some((start, arrow))
    }

    /// Whether the brace opens the branches of Kotlin's `when`.
    fn is_selection(&self, brace: usize) -> bool {
        if self.before(brace) != ")" {
            return self.before(brace) == "when";
        }
        let mut depth = 0usize;
        for at in (0..brace).rev().take(HEAD) {
            match self.at(at) {
                ")" => depth += 1,
                "(" => {
                    depth -= 1;
                    if depth == 0 {
                        return self.before(at) == "when";
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Whether an arrow in Kotlin belongs to a branch and not to a closure.
    fn in_selection(&self, arrow: usize) -> bool {
        self.file_type == FileType::Kotlin && self.header(arrow).is_none()
    }

    fn in_pattern(&self, index: usize) -> bool {
        let behind = self.bound.partition_point(|&(start, _)| start < index);
        behind > 0 && self.bound[behind - 1].1 > index
    }

    fn role(&self, index: usize) -> Role {
        if self.file_type == FileType::Php {
            return self.php_role(index);
        }
        let word = self.at(index);
        let before = self.before(index);
        let after = self.at(index + 1);
        // `0..LIMIT` is a range, `row.limit` a member.
        let range = before == "." && index > 1 && self.at(index - 2).ends_with('.');
        // A member, an annotation, a call, a qualifier.
        if (before == "." && !range)
            || matches!(before, "@" | "#" | "\\")
            || (before == ">" && index > 1 && self.operator(index - 2, "->") && self.is_c())
            || (before == ":" && index > 1 && self.operator(index - 2, "::"))
            || after == "("
            || self.operator(index + 1, "::")
        {
            return Role::Other;
        }
        let constant = is_constant_name(word);
        if self.in_pattern(index) && !constant {
            let element = matches!(before, "(" | "[" | "," | "{" | "case" | ":" | "&" | "*")
                && (matches!(after, ")" | "]" | "," | ":" | "in" | "if" | "where")
                    || self.arrow(index + 1));
            if element {
                return Role::Declared;
            }
        }
        // `limit -> ..`, `limit => ..`, `{ limit in`, `limit <- rows`; a branch of a selection:
        // `case LIMIT =>`, `LIMIT -> ..`.
        if self.arrow(index + 1) || self.operator(index + 1, "<-") || after == "in" {
            let branch = before == "case" && self.file_type != FileType::Scala;
            return if branch || constant || (after == "-" && self.in_selection(index + 1)) {
                Role::Read
            } else {
                Role::Declared
            };
        }
        if let Some(role) = self.labelled(index, before, after) {
            return role;
        }
        if index > 0 && self.tokens[index - 1].kind == Tok::Word && self.continues(index) {
            return self.behind_word(index, before, after);
        }
        // `int[] limit`, `List<Row> limit`, `Row? limit`.
        if self.continues(index)
            && (before == "]" || (before == ">" && self.closes_type(index - 1)))
        {
            return Role::Declared;
        }
        let ends = self.assigns(index + 1) || matches!(after, ";" | "," | ")");
        if (before == "?" && ends) || self.is_declarator(index) {
            return Role::Declared;
        }
        Role::Read
    }

    /// A bare name in a PHP expression is a constant: locals carry a `$`.
    fn php_role(&self, index: usize) -> Role {
        let before = self.before(index);
        let after = self.at(index + 1);
        let member = index > 1
            && (self.operator(index - 2, "->") || self.operator(index - 2, "::"))
            || self.operator(index + 1, "::");
        // `LIMIT $row`, `LIMIT|null $row`, `App\LIMIT\Row`, `f(LIMIT: 5)`.
        let other = matches!(after, "(" | "$" | "\\" | "&")
            || self
                .tokens
                .get(index + 1)
                .is_some_and(|next| next.kind == Tok::Word)
                && !matches!(after, "and" | "or" | "xor" | "instanceof" | "as")
            || (after == ":" && matches!(before, "(" | ","))
            || (after == "|" && matches!(before, "(" | "," | ":" | "?"));
        let declared = before == "$"
            || matches!(
                before,
                "new"
                    | "function"
                    | "class"
                    | "interface"
                    | "trait"
                    | "enum"
                    | "const"
                    | "use"
                    | "namespace"
                    | "instanceof"
                    | "extends"
                    | "implements"
                    | "insteadof"
                    | "goto"
            );
        if member || other || declared {
            Role::Other
        } else {
            Role::Read
        }
    }

    /// The type in front of a constant or enum case: `Limits::MAX`, `self::MAX`, `Limits.MAX`.
    fn owner(&self, index: usize) -> Option<&'s str> {
        // `this->kLimit` in C++.
        if self.file_type == FileType::Cpp
            && index > 2
            && self.operator(index - 2, "->")
            && self.at(index - 3) == "this"
            && self.tokens[index].kind == Tok::Word
            && self.at(index + 1) != "("
        {
            return Some("this");
        }
        let paths = matches!(self.file_type, FileType::Php | FileType::Cpp);
        let owner = index.checked_sub(if paths { 3 } else { 2 })?;
        let joined = if paths {
            self.operator(index - 2, "::")
        } else {
            self.before(index) == "."
        };
        let named = joined
            && self.tokens[index].kind == Tok::Word
            && self.tokens[owner].kind == Tok::Word
            && self.at(index) != "class"
            && self.at(index + 1) != "(";
        if !named {
            return None;
        }
        let head = self.at(owner);
        let before = self.before(owner);
        // `row.Limits.MAX`, `std::Limits::MAX`: more than the type stands in front.
        let whole = match self.file_type {
            FileType::Php => before != "$",
            _ => {
                let own = if self.file_type == FileType::Swift {
                    "self"
                } else {
                    "this"
                };
                (head == own || head.starts_with(|ch: char| ch.is_ascii_uppercase()))
                    && !matches!(before, "." | "@" | "$")
                    && !(paths && owner > 1 && self.operator(owner - 2, "::"))
            }
        };
        whole.then_some(head)
    }

    /// Whether types follow their names: `val limit: Int`.
    fn names_first(&self) -> bool {
        matches!(
            self.file_type,
            FileType::Kotlin | FileType::Swift | FileType::Scala
        )
    }

    fn behind_word(&self, index: usize, before: &str, after: &str) -> Role {
        if self.names_first() {
            // `from limit: Int` has a label in front of the parameter; `a max limit` is a call.
            let declared = after == ":" || DECLARES.contains(&before);
            return if declared { Role::Declared } else { Role::Read };
        }
        // `PREFIX LIMIT` in C joins string literals.
        if BEFORE_VALUE.contains(&before) || (self.is_c() && is_constant_name(before)) {
            return Role::Read;
        }
        // The type of a declaration: `static OpCode read`, `const Row *row`, `final List<Row> x`.
        let typed = (self
            .tokens
            .get(index + 1)
            .is_some_and(|next| next.kind == Tok::Word)
            && self.continues(index + 1)
            && !BEFORE_VALUE.contains(&after))
            || matches!(after, "*" | "&" | "<" | "." | "?");
        if typed { Role::Other } else { Role::Declared }
    }

    fn is_c(&self) -> bool {
        matches!(self.file_type, FileType::C | FileType::Cpp)
    }

    /// `f(limit: 5)`, `f(limit = 5)`, `new Row { limit = 5 }`, a parameter `limit: Int`, a jump
    /// target `limit:`.
    fn labelled(&self, index: usize, before: &str, after: &str) -> Option<Role> {
        if after == ":" {
            return match before {
                "(" | "," => {
                    let kind = self.at(index + 2);
                    let typed = matches!(kind, "(" | "[" | "@")
                        || (kind.starts_with(|ch: char| ch.is_ascii_uppercase())
                            && !is_constant_name(kind));
                    Some(if typed { Role::Declared } else { Role::Label })
                }
                "[" if self.file_type == FileType::Groovy => Some(Role::Label),
                ";" | "{" | "}" | "goto" => Some(Role::Label),
                _ => None,
            };
        }
        if before == "goto" {
            return Some(Role::Label);
        }
        if !self.assigns(index + 1) {
            return None;
        }
        if self.file_type == FileType::Scala && self.in_generators(index) {
            return Some(Role::Declared);
        }
        match before {
            // The capture of a C++ lambda.
            "[" => Some(Role::Declared),
            "(" if !self.is_c() => Some(Role::Label),
            "," if !self.is_declarator(index) => Some(Role::Label),
            "{" if self.file_type == FileType::CSharp => {
                let made = (0..index - 1)
                    .rev()
                    .take(HEAD)
                    .find(|&at| {
                        self.tokens[at].kind != Tok::Word
                            && !matches!(self.at(at), "." | "<" | ">" | "," | "(" | ")")
                            || self.at(at) == "new"
                    })
                    .is_some_and(|at| self.at(at) == "new");
                made.then_some(Role::Label)
            }
            _ => None,
        }
    }

    /// `for { row <- rows; limit = row.size } yield limit`.
    fn in_generators(&self, index: usize) -> bool {
        let mut depth = 0usize;
        for at in (0..index).rev().take(HEAD) {
            match self.at(at) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" if depth > 0 => depth -= 1,
                "(" | "[" | "{" => return self.before(at) == "for",
                _ => {}
            }
        }
        false
    }

    /// A further name of a declaration, `int a = 1, limit;`, or one behind a pointer or reference
    /// mark, `row *limit = 0;`, `for (auto &limit : rows)`.
    fn is_declarator(&self, index: usize) -> bool {
        if self.names_first() {
            return false;
        }
        let after = self.at(index + 1);
        if !(self.assigns(index + 1) || matches!(after, ";" | "," | "[" | ")" | ":" | "{")) {
            return false;
        }
        let mut last = index;
        while self.is_c() && last > 0 && matches!(self.before(last), "*" | "&") {
            last -= 1;
        }
        let marked = last < index;
        // `int (*limit)(int)`.
        if marked && self.before(last) == "(" && after == ")" && self.at(index + 2) == "(" {
            return last > 1 && self.tokens[last - 2].kind == Tok::Word;
        }
        if !(marked || self.before(index) == ",") {
            return false;
        }
        let mut depth = 0usize;
        let mut start = None;
        for at in (0..last).rev().take(HEAD) {
            match self.at(at) {
                // The end of a block, not of an initializer: `} int a, limit;`.
                "}" if depth == 0 && self.tokens[at + 1].kind == Tok::Word => {
                    start = Some(at);
                    break;
                }
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" if depth > 0 => depth -= 1,
                ";" | "{" | "(" | "[" if depth == 0 => {
                    start = Some(at);
                    break;
                }
                _ => {}
            }
        }
        let Some(start) = start else {
            return false;
        };
        let first = start + 1;
        let opener = self.at(start);
        let statement = matches!(opener, ";" | "{" | "}")
            || (opener == "(" && matches!(self.before(start), "for" | "catch"));
        if BEFORE_VALUE.contains(&self.at(first)) || self.tokens[first].kind != Tok::Word {
            return false;
        }
        if !statement {
            return marked && matches!(self.at(first), "const" | "auto");
        }
        // `int n = size * limit;` multiplies.
        if marked
            && self.before(last) != ","
            && !(first..last).all(|at| {
                self.tokens[at].kind == Tok::Word || matches!(self.at(at), ":" | "<" | ">" | ",")
            })
        {
            return false;
        }
        // Behind the type stands a name or its mark; behind a value an operator or a call.
        let mut at = first;
        while at < index {
            let next = self.at(at + 1);
            if self.tokens[at + 1].kind == Tok::Word || matches!(next, "*" | "&") {
                return true;
            }
            if next == "<" {
                return true;
            }
            if self.operator(at + 1, "::") {
                at += 3;
            } else if next == "." || next == "?" || next == "[" {
                at += 2;
            } else {
                return false;
            }
        }
        false
    }

    /// The token behind the cases that a Swift `case` declares, `case red, green = 2`; the index
    /// itself for the branch of a `switch`, which ends with a colon.
    fn enumerators_end(&self, case: usize) -> usize {
        let mut depth = 0i32;
        let mut line = self.tokens[case].line;
        for index in case + 1..self.tokens.len() {
            let token = &self.tokens[index];
            if depth == 0 && token.line != line && self.at(index - 1) != "," {
                return index;
            }
            line = token.line;
            match self.at(index) {
                "(" | "[" | "{" => depth += 1,
                "}" if depth == 0 => return index,
                ")" | "]" | "}" => depth -= 1,
                ":" if depth == 0 => return case,
                _ => {}
            }
        }
        self.tokens.len()
    }

    /// Whether the `>` at `close` ends the arguments of a type.
    fn closes_type(&self, close: usize) -> bool {
        let mut depth = 0usize;
        for index in (0..=close).rev().take(40) {
            match self.at(index) {
                ">" => depth += 1,
                "<" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return true;
                    }
                }
                "," | "." | "?" | "[" | "]" | "*" | "&" | ":" => {}
                _ if self.tokens[index].kind == Tok::Word => {}
                _ => return false,
            }
        }
        false
    }
}
