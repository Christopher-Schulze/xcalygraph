//! Where a file names a field: `row.size`, `this.size = 1`, `[row setSize:1]`, `Row { size: 1 }`.
//! Read when somebody asks for a field (`crate::app::query::fields`); an index of every field use
//! would cost each build what few questions need.

use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::filetype::FileType;

/// What happens to the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Write,
    /// `size += 1`
    Update,
    Read,
}

/// Whose field it is, as the text says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Receiver {
    /// `this.size`, `self.size`, `@size`, `_size` of Objective-C
    Own,
    /// `size` alone: a field where the language reads one without a receiver, else a local.
    Bare,
    /// `row`, `this.row`, `load().row`
    Path(String),
    /// `Row` of `Row { size: 1 }` and `Row(size = 1)`
    Made(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldUse {
    pub line: u32,
    pub receiver: Receiver,
    pub access: Access,
    /// The word stands where a name is declared: `int size = 1`, `var size`.
    pub declares: bool,
    /// `row.size(1)`: a field that holds a function, unless the type of `row` has such a method.
    pub called: bool,
}

/// Whether a bare name may be a field of the class around it.
pub fn reads_bare_fields(file_type: FileType) -> bool {
    matches!(
        file_type,
        FileType::Java
            | FileType::CSharp
            | FileType::Razor
            | FileType::Xaml
            | FileType::Kotlin
            | FileType::Scala
            | FileType::Groovy
            | FileType::Swift
            | FileType::Cpp
            | FileType::Dart
            | FileType::VbNet
            | FileType::Ruby
            | FileType::Pascal
            | FileType::Solidity
            | FileType::Apex
    )
}

fn lexer(file_type: FileType, source: &[u8]) -> Lexer<'_> {
    match file_type {
        #[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
        FileType::C | FileType::Cpp | FileType::ObjC => Lexer::new_c(source),
        #[cfg(feature = "lang-kotlin")]
        FileType::Kotlin => Lexer::new_kt(source),
        #[cfg(feature = "lang-swift")]
        FileType::Swift => Lexer::new_sw(source),
        #[cfg(feature = "lang-ruby")]
        FileType::Ruby => Lexer::new_rb(source),
        #[cfg(feature = "lang-python")]
        FileType::Python => Lexer::new_py(source),
        #[cfg(feature = "lang-rust")]
        FileType::Rust => Lexer::new_rs(source),
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        FileType::JavaScript
        | FileType::TypeScript
        | FileType::Vue
        | FileType::Svelte
        | FileType::Astro => Lexer::new_ts(source),
        FileType::Dart => Lexer::new_dart(source),
        _ => Lexer::new(source),
    }
}

/// The tokens of a file without its comments. The values inside a text are tokens as well:
/// `$"{row.Size}"`, `"$size"`.
fn tokens(file_type: FileType, source: &str) -> Vec<Token> {
    let bytes = source.as_bytes();
    let read = match file_type {
        #[cfg(feature = "lang-csharp")]
        FileType::CSharp => super::fast::csharp_tokens::tokens(bytes),
        #[cfg(feature = "lang-dart")]
        FileType::Dart => super::fast::dart_tokens::tokens(bytes),
        #[cfg(feature = "lang-groovy")]
        FileType::Groovy => super::fast::groovy_tokens::tokens(source),
        #[cfg(feature = "lang-scala")]
        FileType::Scala => super::fast::scala_tokens::tokens(source),
        _ => Vec::new(),
    };
    // They stop with a `bad` token at what the language does not allow.
    let read = if read.last().is_some_and(|last| !last.bad) {
        read
    } else {
        lexer(file_type, bytes).collect()
    };
    // `$$"$name"` of Kotlin: one sign is text.
    let plain_signs = file_type == FileType::Kotlin && source.contains("$$\"");
    let mut tokens: Vec<Token> = Vec::with_capacity(read.len());
    for token in read {
        let text = &bytes[token.start as usize..token.end as usize];
        let before = tokens.last().filter(|last| last.end == token.start);
        let holds = token.kind == Tok::Str
            && match file_type {
                FileType::Dart | FileType::Groovy | FileType::Php => true,
                FileType::Kotlin => !plain_signs,
                // `s"$size"`
                FileType::Scala => {
                    text.starts_with(b"}") || before.is_some_and(|last| last.kind == Tok::Word)
                }
                // `$"{row.Size}"`
                FileType::VbNet => before.is_some_and(|last| bytes[last.start as usize] == b'$'),
                _ => false,
            };
        match token.kind {
            Tok::LineComment | Tok::BlockComment => {}
            // `#region Size`
            Tok::Regex if file_type == FileType::CSharp => {}
            // `@size` is the name `size`.
            Tok::Word if file_type == FileType::CSharp && text.starts_with(b"@") => {
                tokens.push(Token {
                    start: token.start + 1,
                    ..token
                });
            }
            // Every sign stands alone here: `?.` of Dart.
            Tok::Punct if text.len() > 1 && text.is_ascii() => {
                tokens.extend((token.start..token.end).map(|start| Token {
                    start,
                    end: start + 1,
                    ..token
                }));
            }
            _ if holds => cut_text(file_type, bytes, token, &mut tokens),
            _ => tokens.push(token),
        }
    }
    tokens
}

/// Cuts a text at the values in it and reads them as code.
fn cut_text(file_type: FileType, bytes: &[u8], text: Token, tokens: &mut Vec<Token>) {
    let end = text.end as usize;
    let lines =
        |from: usize, to: usize| memchr::memchr_iter(b'\n', &bytes[from..to]).count() as u32;
    let mut rest = text;
    let mut at = text.start as usize;
    while at < end {
        let escaped = match file_type {
            FileType::Scala => bytes[at..end].starts_with(b"$$"),
            FileType::VbNet => bytes[at..end].starts_with(b"{{"),
            _ => bytes[at] == b'\\',
        };
        if escaped {
            at += 2;
            continue;
        }
        let Some(value) = value_in_text(file_type, &bytes[..end], at) else {
            at += 1;
            continue;
        };
        let line = rest.line + lines(rest.start as usize, value.start);
        tokens.push(Token {
            end: value.start as u32,
            ..rest
        });
        tokens.extend(lexer(file_type, &bytes[value.clone()]).map(|token| Token {
            start: token.start + value.start as u32,
            end: token.end + value.start as u32,
            line: token.line + line - 1,
            ..token
        }));
        rest = Token {
            start: value.end as u32,
            line: line + lines(value.start, value.end),
            ..rest
        };
        at = value.end;
    }
    tokens.push(rest);
}

/// The value that starts at `at` in a text: `$size`, `$row.size` of Groovy, `$row->size` and
/// `{$row->size}` of PHP, `{row.Size}` of VB.NET.
fn value_in_text(file_type: FileType, text: &[u8], at: usize) -> Option<std::ops::Range<usize>> {
    let starts = |at: usize| {
        text.get(at)
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_' || *byte >= 0x80)
    };
    let behind = |from: usize| {
        let part = |byte: &&u8| byte.is_ascii_alphanumeric() || **byte == b'_' || **byte >= 0x80;
        from + text[from..].iter().take_while(part).count()
    };
    let php = file_type == FileType::Php;
    match text[at] {
        b'{' if file_type == FileType::VbNet || php && text.get(at + 1) == Some(&b'$') => {
            let mut depth = 0_usize;
            let length = text[at..].iter().position(|byte| {
                match byte {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })?;
            Some(at + 1..at + length)
        }
        b'$' if starts(at + 1) && file_type != FileType::VbNet => {
            let mut end = behind(at + 1);
            if php {
                let arrow = [&b"->"[..], b"?->"]
                    .iter()
                    .find(|arrow| text[end..].starts_with(arrow))
                    .map_or(0, |arrow| arrow.len());
                if arrow > 0 && starts(end + arrow) {
                    end = behind(end + arrow);
                }
                // The code of PHP names a variable with its sign.
                return Some(at..end);
            }
            while file_type == FileType::Groovy && text.get(end) == Some(&b'.') && starts(end + 1) {
                end = behind(end + 1);
            }
            Some(at + 1..end)
        }
        _ => None,
    }
}

/// What stands in front of the `{` of an initializer of C#.
enum Initialized<'t> {
    /// `new Row {`
    Type(&'t str),
    /// `row with {`, the tokens of the receiver
    Copy(usize, usize),
    /// `new {`, `new() {`
    Unknown,
    /// No initializer.
    Block,
}

/// Every place in the file that may name the field.
pub fn uses(file_type: FileType, source: &str, field: &str) -> Vec<FieldUse> {
    let plain;
    let source = if file_type == FileType::VbNet {
        plain = without_vb_comments(source);
        plain.as_str()
    } else {
        source
    };
    let tokens = tokens(file_type, source);
    let words = Words {
        words: TokenText {
            text: source,
            tokens,
        },
        file_type,
    };
    let mut initial = field.chars();
    let setter = initial.next().map_or(String::new(), |first| {
        format!("set{}{}", first.to_uppercase(), initial.as_str())
    });
    let held = format!(
        "{}{field}",
        if file_type == FileType::Ruby {
            "@"
        } else {
            "_"
        }
    );
    let prefixed = matches!(file_type, FileType::Ruby | FileType::ObjC);
    let hidden: Vec<std::ops::Range<usize>> = if file_type == FileType::CSharp {
        (0..words.tokens.len())
            .filter(|&at| words.at(at) == field)
            .filter_map(|at| words.hidden(at))
            .collect()
    } else {
        Vec::new()
    };
    (0..words.tokens.len())
        .filter(|at| words.before(*at, 1) == "." || !hidden.iter().any(|range| range.contains(at)))
        .filter_map(|at| match words.at(at) {
            word if word == field => words.named(at),
            word if prefixed && word == held => {
                Some(words.found(at, Receiver::Own, words.access(at, at)))
            }
            word if file_type == FileType::ObjC && word == setter => words.sent(at),
            _ => None,
        })
        .collect()
}

/// `'` starts a comment of VB.NET; everything else reads like the other languages.
fn without_vb_comments(source: &str) -> String {
    let mut plain = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let mut quoted = false;
        let comment = line.char_indices().find(|&(_, ch)| {
            quoted ^= ch == '"';
            ch == '\'' && !quoted
        });
        match comment {
            Some((at, _)) => {
                plain.push_str(&line[..at]);
                if line.ends_with('\n') {
                    plain.push('\n');
                }
            }
            None => plain.push_str(line),
        }
    }
    plain
}

struct Words<'t> {
    words: TokenText<'t>,
    file_type: FileType,
}

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.words
    }
}

impl Words<'_> {
    fn found(&self, at: usize, receiver: Receiver, access: Access) -> FieldUse {
        FieldUse {
            line: self.tokens[at].line,
            receiver,
            access,
            declares: false,
            called: self.at(at + 1) == "(",
        }
    }

    fn before(&self, at: usize, steps: usize) -> &str {
        at.checked_sub(steps).map_or("", |at| self.at(at))
    }

    /// The token at `at` is the name of the field.
    fn named(&self, at: usize) -> Option<FieldUse> {
        // `row.size(1)` is a method, where a class cannot have a field of that name beside it.
        let called = self.at(at + 1) == "(" && self.joined(at);
        let holds = matches!(
            self.file_type,
            FileType::Go
                | FileType::C
                | FileType::Cpp
                | FileType::Zig
                | FileType::Python
                | FileType::JavaScript
                | FileType::TypeScript
                | FileType::Vue
                | FileType::Svelte
                | FileType::Astro
                | FileType::CSharp
                | FileType::VbNet
                | FileType::Dart
                | FileType::Swift
        );
        if called && !(holds && self.access_operator(at).is_some()) {
            // `Row(int size) : size(size) {}` of C++
            let initializes = self.file_type == FileType::Cpp
                && matches!(self.before(at, 1), ":" | ",")
                && self.enclosing(at).is_none_or(|open| self.at(open) == "{");
            return initializes.then(|| {
                let mut found = self.found(at, Receiver::Own, Access::Write);
                found.called = false;
                found
            });
        }
        // `namespace Shop.Size;`, `using Size;`
        if self.file_type == FileType::CSharp && self.names_a_namespace(at) {
            return None;
        }
        if let Some(end) = self.access_operator(at) {
            // `Shop.Models.Size size = ..`
            let next = self.at(at + 1);
            let typed = self.file_type == FileType::CSharp
                && self.is_word(at + 1)
                && !matches!(
                    next,
                    "is" | "as"
                        | "and"
                        | "or"
                        | "switch"
                        | "with"
                        | "when"
                        | "in"
                        | "on"
                        | "equals"
                        | "into"
                        | "select"
                        | "where"
                        | "orderby"
                        | "group"
                        | "ascending"
                        | "descending"
                        | "let"
                        | "join"
                        | "from"
                        | "by"
                );
            if typed {
                return None;
            }
            let start = self.receiver_start(end)?;
            // `new Shop.Size()`, `typeof(Shop.Size)`
            let before = self.before(start, 1);
            if self.file_type == FileType::CSharp
                && (before == "new" || before == "(" && self.before(start, 2) == "typeof")
            {
                return None;
            }
            let receiver = self.receiver(start, end);
            return Some(self.found(at, receiver, self.access(start, at)));
        }
        let (before, next) = (self.before(at, 1), self.at(at + 1));
        if self.file_type == FileType::ObjC && next == "]" {
            // `[row size]`, `[[self row] size]`
            let start = if before == "]" {
                self.opening(at - 1)?
            } else {
                at.checked_sub(1)?
            };
            if self.before(start, 1) != "[" {
                return None;
            }
            let receiver = self.receiver(start, at);
            return Some(self.found(at, receiver, Access::Read));
        }
        // `$size` of PHP is a local but where the class declares it, `:size` of Ruby a symbol.
        if before == "$" {
            let mut found = self.found(at, Receiver::Bare, Access::Read);
            found.declares = true;
            return Some(found);
        }
        if self.file_type == FileType::Ruby && before == ":" {
            return None;
        }
        // `Row { size: 1 }`, `Row(size = 1)`, `f(size: 1)`
        let label = next == ":" && self.at(at + 2) != ":" && self.at(at + 2) != "="
            || next == "=" && !matches!(self.at(at + 2), "=" | ">");
        if label && matches!(before, "{" | "(" | ",") {
            let open = self.enclosing(at)?;
            let made = self.before(open, 1);
            // `struct Row { size: u32 }` declares.
            let declares = (2..8).map(|steps| self.before(open, steps)).any(|word| {
                matches!(
                    word,
                    "struct"
                        | "class"
                        | "interface"
                        | "enum"
                        | "union"
                        | "record"
                        | "trait"
                        | "type"
                )
            });
            let class = !declares
                && (made.starts_with(char::is_uppercase)
                    || self.file_type == FileType::Go && self.is_word(open.saturating_sub(1)));
            if self.file_type == FileType::CSharp && self.at(open) == "{" {
                // `row is Row { Size: 1 }`
                if next == ":" {
                    let class = self.at(open.checked_sub(1)?);
                    return (open > 0 && self.is_word(open - 1) && class != "is")
                        .then(|| self.found(at, Receiver::Made(class.to_owned()), Access::Read));
                }
                match self.initialized(open) {
                    Initialized::Block => {}
                    Initialized::Unknown => return None,
                    Initialized::Type(class) => {
                        let made = Receiver::Made(class.to_owned());
                        return Some(self.found(at, made, Access::Write));
                    }
                    Initialized::Copy(start, end) => {
                        let receiver = self.receiver(start, end);
                        return Some(self.found(at, receiver, Access::Write));
                    }
                }
            }
            let list = self.at(open) == "(" || next == ":";
            if list && class && open > 0 {
                return Some(self.found(at, Receiver::Made(made.to_owned()), Access::Write));
            }
            if self.at(open) == "(" {
                return None;
            }
        }
        let mut found = self.found(at, Receiver::Bare, self.access(at, at));
        found.declares = self.declares(at);
        Some(found)
    }

    /// `[row setSize:1]`
    fn sent(&self, at: usize) -> Option<FieldUse> {
        let before = at.checked_sub(1)?;
        if self.at(at + 1) != ":" {
            return None;
        }
        let start = if matches!(self.at(before), "]" | ")") {
            self.opening(before)?
        } else {
            before
        };
        let start = if self.before(start, 1) == "." {
            self.receiver_start(at)?
        } else {
            start
        };
        (self.before(start, 1) == "[")
            .then(|| self.found(at, self.receiver(start, at), Access::Write))
    }

    /// The index behind the receiver if an operator of member access stands in front of `at`.
    fn access_operator(&self, at: usize) -> Option<usize> {
        let mut end = match (self.before(at, 2), self.before(at, 1)) {
            // `a..size` is a range.
            (".", ".") => return None,
            (_, ".") => at - 1,
            ("-", ">") => at - 2,
            // `self::$size`
            (":", "$") if self.before(at, 3) == ":" => at - 3,
            _ => return None,
        };
        while end > 0 && matches!(self.at(end - 1), "?" | "!") {
            end -= 1;
        }
        Some(end)
    }

    fn opening(&self, close: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for at in (0..=close).rev() {
            match self.at(at) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The bracket around the token at `at`.
    fn enclosing(&self, at: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for index in (0..at).rev() {
            match self.at(index) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" if depth == 0 => return Some(index),
                "(" | "[" | "{" => depth -= 1,
                _ => {}
            }
        }
        None
    }

    /// The first token of the receiver that ends in front of `end`.
    fn receiver_start(&self, end: usize) -> Option<usize> {
        let mut at = end.checked_sub(1)?;
        loop {
            while matches!(self.at(at), ")" | "]") {
                at = self.opening(at)?;
                // `(row).size`, `[self row].size`
                let called = at > 0
                    && (self.is_word(at - 1) || matches!(self.at(at - 1), ")" | "]"))
                    && self.joined(at - 1);
                if !called {
                    return Some(at);
                }
                at -= 1;
            }
            if !self.is_word(at) {
                return None;
            }
            if at > 0 && self.at(at - 1) == "$" {
                at -= 1;
            }
            match self.access_operator(at) {
                Some(end) => at = end.checked_sub(1)?,
                None => return Some(at),
            }
        }
    }

    /// What the `{` at `open` of C# initializes.
    fn initialized(&self, open: usize) -> Initialized<'_> {
        let Some(mut at) = open.checked_sub(1) else {
            return Initialized::Block;
        };
        match self.at(at) {
            // `row with { Size = 1 }`
            "with" => {
                return self
                    .receiver_start(at)
                    .map_or(Initialized::Unknown, |start| Initialized::Copy(start, at));
            }
            // `new { Size = 1 }`, `Cell = { Size = 1 }`
            "new" | "=" => return Initialized::Unknown,
            _ => {}
        }
        if self.at(at) == ")" {
            let Some(before) = self.opening(at).and_then(|start| start.checked_sub(1)) else {
                return Initialized::Block;
            };
            at = before;
            if self.at(at) == "new" {
                // `Row row = new() { Size = 1 }`
                let stated = at >= 3
                    && self.at(at - 1) == "="
                    && self.is_word(at - 2)
                    && self.is_word(at - 3)
                    && self.at(at - 3) != "var";
                return if stated {
                    Initialized::Type(self.at(at - 3))
                } else {
                    Initialized::Unknown
                };
            }
        }
        if self.at(at) == ">" {
            let mut depth = 0_usize;
            loop {
                match self.at(at) {
                    ">" => depth += 1,
                    "<" => depth -= 1,
                    _ => {}
                }
                let Some(before) = at.checked_sub(1) else {
                    return Initialized::Block;
                };
                at = before;
                if depth == 0 {
                    break;
                }
            }
        }
        let class = at;
        while at >= 2 && self.is_word(at) && self.at(at - 1) == "." {
            at -= 2;
        }
        if self.is_word(class) && self.before(at, 1) == "new" {
            Initialized::Type(self.at(class))
        } else {
            Initialized::Block
        }
    }

    /// Whether the name at `at` stands in a `namespace` or `using` line.
    fn names_a_namespace(&self, at: usize) -> bool {
        let start = (0..at)
            .rev()
            .find(|&at| matches!(self.at(at), ";" | "{" | "}"))
            .map_or(0, |before| before + 1);
        self.at(start) == "namespace"
            || self.at(start) == "global"
            || self.at(start) == "using" && !matches!(self.at(start + 1), "(" | "var")
    }

    /// Where a local of C# hides a member of its name: the block around it, the body of a loop
    /// or of a lambda. `None` for a member and for the parameters of a method.
    fn hidden(&self, at: usize) -> Option<std::ops::Range<usize>> {
        let (before, next) = (self.before(at, 1), self.at(at + 1));
        let arrow = |at: usize| self.at(at) == "=" && self.at(at + 1) == ">" && self.joined(at);
        let body = |arrow: usize| {
            let start = arrow + 2;
            if self.at(start) == "{" {
                return self.behind(start);
            }
            (start..self.tokens.len())
                .try_fold(0_usize, |depth, at| match self.at(at) {
                    "(" | "[" | "{" => Ok(depth + 1),
                    ")" | "]" | "}" if depth == 0 => Err(at),
                    ")" | "]" | "}" => Ok(depth - 1),
                    "," | ";" if depth == 0 => Err(at),
                    _ => Ok(depth),
                })
                .err()
        };
        if arrow(at + 1) && matches!(before, "(" | "," | "=" | "return" | "async" | ">") {
            return Some(at..body(at + 1)?);
        }
        let open = self.enclosing(at)?;
        if self.at(open) == "(" {
            let close = self.behind(open)? - 1;
            let start = self.before(open, 1);
            if arrow(close + 1) && matches!(before, "(" | ",") | self.is_word(at.checked_sub(1)?) {
                return Some(at..body(close + 1)?);
            }
            // `foreach (var size in ..)`, `using (var size = ..)`
            if self.declares(at) && matches!(start, "foreach" | "for" | "using" | "fixed" | "catch")
            {
                let end = if self.at(close + 1) == "{" {
                    self.behind(close + 1)?
                } else {
                    (close..self.tokens.len()).find(|&at| self.at(at) == ";")? + 1
                };
                return Some(open..end);
            }
            // `var (size, rest) = pair;`, `if (x is Row size)`, `Read(out var size)`
            let tuple = start == "var" && matches!(before, "(" | ",") && matches!(next, "," | ")");
            let pattern = self.is_word(at.checked_sub(1)?)
                && (self.before(at, 2) == "is" || self.before(at, 2) == "out");
            if !tuple && !pattern {
                return None;
            }
        } else if !self.declares(at) {
            return None;
        }
        let block = (0..=open)
            .rev()
            .scan(0_usize, |depth, at| {
                match self.at(at) {
                    ")" | "]" | "}" => *depth += 1,
                    "(" | "[" | "{" if *depth > 0 => *depth -= 1,
                    "{" => return Some(Some(at)),
                    _ => {}
                }
                Some(None)
            })
            .flatten()
            .next()?;
        (!self.is_type_body(block)).then(|| self.behind(block).map(|end| block..end))?
    }

    /// Whether the `{` at `open` is the body of a type.
    fn is_type_body(&self, open: usize) -> bool {
        (0..open)
            .rev()
            .take_while(|&at| !matches!(self.at(at), ";" | "{" | "}"))
            .any(|at| {
                matches!(
                    self.at(at),
                    "class" | "struct" | "record" | "interface" | "enum"
                )
            })
    }

    /// `Row` of `((Row)x)` in C#.
    fn cast(&self, start: usize, end: usize) -> Option<&str> {
        if self.file_type != FileType::CSharp || self.at(start + 1) != "(" {
            return None;
        }
        let close = self.behind(start + 1)? - 1;
        let class = (start + 2..close)
            .take_while(|&at| self.is_word(at) || self.at(at) == ".")
            .filter(|&at| self.is_word(at))
            .last()?;
        let value = self.is_word(close + 1) || self.at(close + 1) == "(";
        (value && close + 1 < end).then(|| self.at(class))
    }

    /// The receiver between two tokens: names, calls as `()` and elements as `[]`.
    fn receiver(&self, start: usize, end: usize) -> Receiver {
        let mut path = String::new();
        let mut at = start;
        while at < end {
            match self.at(at) {
                open @ ("(" | "[") => {
                    let Some(behind) = self.behind(at) else {
                        break;
                    };
                    if at == start
                        && behind == end
                        && let Some(class) = self.cast(start, end)
                    {
                        return Receiver::Made(class.to_owned());
                    }
                    if at == start && behind == end {
                        // `(row).size`, `[self row].size`
                        return Receiver::Path("()".to_owned());
                    }
                    path.push_str(if open == "(" { "()" } else { "[]" });
                    at = behind;
                }
                "-" | "?" | "!" | "$" => at += 1,
                ">" | "." => {
                    path.push('.');
                    at += 1;
                }
                text => {
                    path.push_str(text);
                    at += 1;
                }
            }
        }
        match path.as_str() {
            "this" | "self" | "Self" | "cls" | "static" | "Me" | "MyClass" => Receiver::Own,
            _ => Receiver::Path(path),
        }
    }

    /// What happens to the member that starts at `start` and whose name is at `at`.
    fn access(&self, start: usize, at: usize) -> Access {
        let next = |steps: usize| self.at(at + steps);
        let sign = |text: &str| matches!(text, "+" | "-");
        if self.file_type == FileType::Pascal {
            return if next(1) == ":" && next(2) == "=" {
                Access::Write
            } else {
                Access::Read
            };
        }
        if next(1) == "=" && !matches!(next(2), "=" | ">" | "~") {
            // `If row.Size = 1` of VB.NET compares.
            let compares = self.file_type == FileType::VbNet
                && start > 0
                && self.tokens[start - 1].line == self.tokens[start].line;
            return if compares {
                Access::Read
            } else {
                Access::Write
            };
        }
        // `size: int = 1` of Python
        if self.file_type == FileType::Python && next(1) == ":" {
            let line = self.tokens[at].line;
            let assigned = (at + 2..self.tokens.len())
                .take_while(|&index| self.tokens[index].line == line)
                .any(|index| self.at(index) == "=");
            if assigned && (start == 0 || self.tokens[start - 1].line != line) {
                return Access::Write;
            }
        }
        let doubled = next(1) == next(2);
        if doubled && sign(next(1)) && self.joined(at + 1)
            || start > 1 && sign(self.at(start - 1)) && self.at(start - 1) == self.at(start - 2)
        {
            return Access::Update;
        }
        let operator = matches!(
            next(1),
            "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "?" | "<" | ">"
        );
        if operator
            && (next(2) == "=" && !matches!(next(1), "<" | ">") && self.joined(at + 1)
                || doubled && next(3) == "=" && self.joined(at + 2))
        {
            return Access::Update;
        }
        if self.before(start, 1) == "delete" || self.before(start, 1) == "del" {
            return Access::Write;
        }
        // `row.size, row.name = 1, "a"`
        if next(1) == "," {
            let line = self.tokens[at].line;
            let mut index = at + 1;
            while self
                .tokens
                .get(index)
                .is_some_and(|token| token.line == line)
            {
                match self.at(index) {
                    "(" | "[" | "{" => match self.behind(index) {
                        Some(behind) => {
                            index = behind;
                            continue;
                        }
                        None => break,
                    },
                    ")" | "]" | "}" | ";" => break,
                    "=" if self.at(index + 1) != "=" && self.at(index - 1) != ":" => {
                        let first = (0..start).rev().find(|&at| self.tokens[at].line != line);
                        let head = first.map_or(0, |at| at + 1);
                        let plain = (head..start).all(|at| {
                            self.is_word(at) || matches!(self.at(at), "." | "," | "*" | "$")
                        });
                        return if plain { Access::Write } else { Access::Read };
                    }
                    _ => {}
                }
                index += 1;
            }
        }
        Access::Read
    }

    /// Whether the `>` at `close` ends type arguments: `List<int> size`, but not `=> size` and
    /// `limit > size`.
    fn closes_types(&self, close: usize) -> bool {
        let mut depth = 0_usize;
        for at in (close.saturating_sub(64)..=close).rev() {
            match self.at(at) {
                ">" => depth += 1,
                "<" => {
                    depth -= 1;
                    if depth == 0 {
                        return at > 0 && self.is_word(at - 1);
                    }
                }
                "," | "." | "?" | "[" | "]" | "(" | ")" | "*" | ":" => {}
                "&" if self.at(at + 1) != "&" => {}
                _ if self.is_word(at) => {}
                _ => return false,
            }
        }
        false
    }

    /// Whether the bare name at `at` is declared there: `int size = 1`, `List<A> size;`, `var size`.
    fn declares(&self, at: usize) -> bool {
        let Some(before) = at.checked_sub(1) else {
            return false;
        };
        // `int Size { get; }` of C#
        let property = self.file_type == FileType::CSharp && self.at(at + 1) == "{";
        let ends = property
            || matches!(
                self.at(at + 1),
                "=" | ";" | "," | ")" | ":" | "in" | "[" | "" | "As"
            );
        if self.is_word(before) {
            let expression = matches!(
                self.at(before),
                "return"
                    | "case"
                    | "in"
                    | "if"
                    | "while"
                    | "else"
                    | "throw"
                    | "yield"
                    | "await"
                    | "not"
                    | "and"
                    | "or"
                    | "is"
                    | "as"
                    | "new"
                    | "when"
                    | "Return"
                    | "If"
                    | "And"
                    | "Or"
                    | "Not"
                    | "unless"
                    | "until"
                    | "puts"
                    | "do"
                    | "then"
                    | "to"
                    | "end"
            );
            let words = matches!(
                self.at(before),
                "var" | "val" | "let" | "const" | "final" | "auto" | "def" | "Dim"
            );
            // The next line of a language without `;` starts with a word as well.
            return words
                || !expression && ends && self.tokens[before].line == self.tokens[at].line;
        }
        let typed = match self.at(before) {
            ">" => self.closes_types(before),
            "]" => true,
            // `int? size;`, not `a ? size : 1`
            "?" if self.file_type == FileType::CSharp => {
                before > 0
                    && self.tokens[before - 1].end == self.tokens[before].start
                    && (self.is_word(before - 1) || matches!(self.at(before - 1), ">" | "]"))
            }
            "*" | "&" => matches!(self.before(at, 3), ";" | "{" | "}" | "(" | ","),
            _ => false,
        };
        typed && ends && self.at(at + 1) != ":" && self.tokens[before].line == self.tokens[at].line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(file_type: FileType, code: &str) -> String {
        uses(file_type, code, "size")
            .into_iter()
            .map(|found| {
                let receiver = match found.receiver {
                    Receiver::Own => "own".to_owned(),
                    Receiver::Bare => "bare".to_owned(),
                    Receiver::Path(path) => path,
                    Receiver::Made(class) => format!("{class}{{}}"),
                };
                let access = match found.access {
                    Access::Write => "w",
                    Access::Update => "u",
                    Access::Read => "r",
                };
                format!(
                    "{receiver}:{access}{}",
                    if found.declares { "!" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn every_language_tells_reads_from_writes() {
        for (file_type, code, expected) in [
            (
                FileType::Java,
                "this.size = row.size; size++; int size = 1; f(size);",
                "own:w row:r bare:u bare:w! bare:r",
            ),
            (
                FileType::Java,
                "a.b().size == 1; x[1].size += 2; row.size();",
                "a.b():r x[]:u",
            ),
            (
                FileType::Go,
                "r.size, r.name = 1, 2\nx := &Row{size: 1}\nif r.size != 2 {}",
                "r:w Row{}:w r:r",
            ),
            (
                FileType::Rust,
                "self.size -= 1; Row { size: 2 }; a.size;",
                "own:u Row{}:w a:r",
            ),
            (
                FileType::Python,
                "self.size: int = 1\nf(size=1)\ndel row.size\nif row.size: pass\n",
                "own:w row:w row:r",
            ),
            (
                FileType::Php,
                "<?php $this->size = 1; $size = 2; self::$size; $a->b?->size;",
                "own:w bare:r! own:r a.b:r",
            ),
            (
                FileType::Ruby,
                "@size ||= 1\nrow.size = 2\nputs @size\nself.size\n",
                "own:u row:w own:r own:r",
            ),
            (
                FileType::CSharp,
                "List<int> size; int A => size; return limit > size; $\"{row.size:x} {{size}}\";",
                "bare:r! bare:r bare:r row:r",
            ),
            (
                FileType::Php,
                "<?php f(\"$a->size {$b->size} \\$c->size\", '$d->size');",
                "a:r b:r",
            ),
            (
                FileType::ObjC,
                "self.size = 1; [row setSize:2]; [row size]; _size; [[self row] size];",
                "own:w row:w row:r own:r ():r",
            ),
            (
                FileType::Kotlin,
                "Row(size = 1); row?.size; val size = 2; use(size = 3)",
                "Row{}:w row:r bare:w!",
            ),
            (
                FileType::Swift,
                "Row(size: 1); self.size += 1; let size: Int = 2",
                "Row{}:w own:u bare:r!",
            ),
            (
                FileType::CSharp,
                "size ??= 1; row!.size = 2; --row.size;",
                "bare:u row:w row:u",
            ),
            (
                FileType::VbNet,
                "Me.size = 1 ' size\nIf row.size = 2 Then\n",
                "own:w row:r",
            ),
            (
                FileType::TypeScript,
                "this.size! ; delete a.size; a?.size; const { size } = a",
                "own:r a:w a:r bare:r",
            ),
            (
                FileType::Cpp,
                "this->size = 1; row->size; Row* size; a.size <<= 2; Row(int b) : a(b), size(b) {}",
                "own:w row:r bare:r! a:u own:w",
            ),
        ] {
            assert_eq!(read(file_type, code), expected, "{code}");
        }
    }

    #[test]
    fn cut_code_ends() {
        let code = "a.size, [b size] = $c->size?.d[1](2).size; [[e f] setSize:1]; {size: x, (size)}; --g.size += 1";
        for file_type in [
            FileType::ObjC,
            FileType::Go,
            FileType::Php,
            FileType::Python,
            FileType::VbNet,
        ] {
            for end in 0..code.len() {
                read(file_type, &code[..end]);
                read(file_type, &code[end..]);
            }
        }
    }
}
