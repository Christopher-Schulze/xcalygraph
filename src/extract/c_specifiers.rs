//! C heads that macros make unreadable for a parser, rewritten with the same byte length before
//! either extraction path reads the file, and the names that the rewriting took away.
//!
//! - `extern "C" {` and its `}` under `__cplusplus` mean nothing in C and become blanks.
//! - A declaration has one type word and one name. Every further plain word in front of it is a
//!   macro (`MEM_STATIC int f(void)`, `int WINAPI f(void)`) and becomes blanks.
//! - A macro call that stands for declarations (`DEFINE_LIST(T)`), an annotation behind a
//!   parameter list and `__attribute__((...))` become blanks.
//! - A function that a macro names, `PRIV(copy)(int n) {` or `PHP_FUNCTION(sum) {`, gets the
//!   head of a function of that name.
//! - `STACK_OF(T) *list` is a type that a macro writes: it becomes one word.

use super::fast::c_passes::{is_keywordish, is_type_keyword};
use super::fast::lexer::{Tok, Token};
use super::function_pointers::code_tokens;
use crate::domain::facts::{Facts, NO_ARITY, Ref, RefKind, SymKind};

/// What the rewriting took out of a file.
#[derive(Default)]
pub struct Rewritten {
    names: Vec<Name>,
    /// The word that stands for a macro type and the text it stands for.
    types: Vec<(String, String)>,
    /// Name, line and written head of the functions that a macro defines.
    functions: Vec<(String, u32, String)>,
}

struct Name {
    kind: RefKind,
    text: String,
    byte: u32,
    line: u32,
    /// The line of the declared name, inside the symbol the macro belongs to.
    declared: u32,
    arity: u8,
}

/// Whether a file of Objective-C also holds C++, whose heads have other words in front: to the rules
/// here `using` in `using namespace std;` is a macro.
fn holds_cpp(source: &[u8]) -> bool {
    let starts_line = |word: &[u8]| {
        memchr::memmem::find_iter(source, word).any(|at| at == 0 || source[at - 1] == b'\n')
    };
    let is_word = |at: usize| {
        source
            .get(at)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    };
    [
        &b"using namespace "[..],
        b"namespace ",
        b"template <",
        b"template<",
        b"class ",
    ]
    .into_iter()
    .any(starts_line)
        || memchr::memmem::find_iter(source, b"::")
            .any(|at| at > 0 && is_word(at - 1) && is_word(at + 2))
}

/// `objc`: the file also has methods and properties.
pub fn rewrite(source: &[u8], objc: bool) -> Option<(Vec<u8>, Rewritten)> {
    if objc && holds_cpp(source) {
        return None;
    }
    let mut out = source.to_vec();
    blank_linkage(source, &mut out);
    let mut rewritten = Rewritten::default();
    if let Ok(text) = std::str::from_utf8(source) {
        let linkage_free = String::from_utf8_lossy(&out).into_owned();
        let mut reader = Reader {
            source: text,
            tokens: code_tokens(&linkage_free, false),
            gone: Vec::new(),
            pairs: Vec::new(),
            out: &mut out,
            rewritten: &mut rewritten,
        };
        if objc {
            reader.member_annotations();
            reader.drop_blanks();
        }
        reader.calls();
        reader.drop_blanks();
        reader.named_by_macros();
        reader.drop_blanks();
        reader.macro_types();
        reader.heads();
    }
    (out != source).then_some((out, rewritten))
}

/// Gives the facts of the rewritten file its names and its written types back.
pub fn restore(mut rewritten: Rewritten, facts: &mut Facts) {
    for (word, written) in &rewritten.types {
        for symbol in &mut facts.symbols {
            if symbol.signature.contains(word.as_str()) {
                symbol.signature = symbol.signature.replace(word.as_str(), written).into();
            }
        }
        for binding in &mut facts.bindings {
            if binding.type_name.contains(word.as_str()) {
                binding.type_name = binding.type_name.replace(word.as_str(), written).into();
            }
        }
        facts.refs.retain(|reference| *reference.name != **word);
    }
    for (name, line, head) in &rewritten.functions {
        let symbol = facts
            .symbols
            .iter_mut()
            .find(|symbol| symbol.line == *line && *symbol.name == **name);
        if let Some(symbol) = symbol {
            symbol.signature = head.as_str().into();
        }
    }
    let mut holders: Vec<(u32, u32, u32)> = (0..)
        .zip(&facts.symbols)
        .filter(|(_, symbol)| symbol.kind() != SymKind::Macro)
        .map(|(at, symbol)| (symbol.line, symbol.end_line, at))
        .collect();
    holders.sort_unstable();
    let mut holders = holders.into_iter().peekable();
    let mut open: Vec<(u32, u32)> = Vec::new();
    rewritten
        .names
        .sort_by_key(|name| (name.declared, name.byte));
    for name in rewritten.names {
        while let Some((_, end, at)) = holders.next_if(|(line, ..)| *line <= name.declared) {
            open.push((end, at));
        }
        while open.last().is_some_and(|(end, _)| *end < name.declared) {
            open.pop();
        }
        let scope = open.last().map(|&(_, at)| at);
        facts.refs.push(Ref {
            kind: name.kind,
            name: name.text.into(),
            qualifier: None,
            scope,
            line: name.line,
            byte: name.byte,
            arity: name.arity,
        });
    }
}

/// Blanks conditions on `__cplusplus` that only open or close `extern "C"`.
fn blank_linkage(source: &[u8], out: &mut [u8]) {
    let (mut opens, mut closes) = (Vec::new(), Vec::new());
    let mut from = 0;
    while let Some(at) = memchr::memmem::find(&source[from..], b"__cplusplus") {
        let at = from + at;
        from = at + 1;
        let line = memchr::memrchr(b'\n', &source[..at]).map_or(0, |end| end + 1);
        let end = |start: usize| {
            memchr::memchr(b'\n', &source[start..]).map_or(source.len(), |end| start + end + 1)
        };
        let compact: Vec<u8> = source[line..end(at)]
            .iter()
            .copied()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        if ![
            &b"#ifdef__cplusplus"[..],
            b"#ifdefined(__cplusplus)",
            b"#ifdefined__cplusplus",
        ]
        .contains(&compact.as_slice())
        {
            continue;
        }
        let body = end(at);
        let mut close = body;
        while close < source.len() && !source[close..].trim_ascii_start().starts_with(b"#") {
            close = end(close);
        }
        // The braces of `extern "C++" { ... }` in the same condition belong to each other.
        let mut depth = 0_usize;
        let mut start = body;
        for line in source[body..close].split_inclusive(|&byte| byte == b'\n') {
            let span = start..start + line.len();
            start = span.end;
            let comment = [&b"//"[..], b"/*"]
                .iter()
                .filter_map(|mark| memchr::memmem::find(line, mark))
                .min();
            let code: Vec<u8> = line[..comment.unwrap_or(line.len())]
                .iter()
                .copied()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect();
            match code.as_slice() {
                b"extern\"C\"{" => opens.push(span),
                b"}" if depth == 0 => closes.push(span),
                _ => {
                    depth += memchr::memchr_iter(b'{', &code).count();
                    depth = depth.saturating_sub(memchr::memchr_iter(b'}', &code).count());
                }
            }
        }
    }
    if opens.len() == closes.len() {
        for span in opens.into_iter().chain(closes) {
            blank(&mut out[span]);
        }
    }
}

fn blank(bytes: &mut [u8]) {
    for byte in bytes {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

struct Reader<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    /// Tokens that became blanks.
    gone: Vec<bool>,
    /// The token behind the closing parenthesis for each opening one, else 0.
    pairs: Vec<u32>,
    out: &'a mut [u8],
    rewritten: &'a mut Rewritten,
}

impl<'a> Reader<'a> {
    fn text(&self, at: usize) -> &'a str {
        self.tokens.get(at).map_or("", |token| {
            &self.source[token.start as usize..token.end as usize]
        })
    }

    fn is_word(&self, at: usize) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| token.kind == Tok::Word)
    }

    fn take(&mut self, kind: RefKind, at: usize, declared: usize) {
        let token = &self.tokens[at];
        self.rewritten.names.push(Name {
            kind,
            text: self.text(at).to_owned(),
            byte: token.start,
            line: token.line,
            declared: self.tokens[declared.min(self.tokens.len() - 1)].line,
            arity: NO_ARITY,
        });
    }

    /// Whether the token closes a function by standing first on its line, whatever the branches
    /// of conditions in between opened twice.
    fn ends_body(&self, at: usize) -> bool {
        let start = self.tokens[at].start as usize;
        self.text(at) == "}" && (start == 0 || self.source.as_bytes()[start - 1] == b'\n')
    }

    fn blank(&mut self, from: usize, to: usize) {
        let start = self.tokens[from].start as usize;
        blank(&mut self.out[start..self.tokens[to - 1].end as usize]);
        self.gone[from..to].fill(true);
    }

    /// The token behind the parenthesis that closes the one at `open`.
    fn behind(&self, open: usize) -> Option<usize> {
        self.pairs
            .get(open)
            .filter(|&&behind| behind > 0)
            .map(|&behind| behind as usize)
    }

    fn pair(&mut self) {
        self.pairs = vec![0; self.tokens.len()];
        let mut open = Vec::new();
        for at in 0..self.tokens.len() {
            match self.text(at) {
                "(" => open.push(at),
                ")" => {
                    if let Some(opener) = open.pop() {
                        self.pairs[opener] = u32::try_from(at + 1).unwrap_or(0);
                    }
                }
                // A statement never ends inside parentheses in readable code.
                "{" | "}" if self.ends_body(at) => open.clear(),
                _ => {}
            }
        }
        self.gone = vec![false; self.tokens.len()];
    }

    fn drop_blanks(&mut self) {
        let mut gone = std::mem::take(&mut self.gone).into_iter();
        self.tokens.retain(|_| !gone.next().unwrap_or(false));
        self.pair();
    }

    /// Blanks attributes, lone macro words and macro calls that are no statement.
    fn calls(&mut self) {
        self.pair();
        let mut depth = 0_usize;
        let mut starts = true;
        let mut at = 0;
        while at < self.tokens.len() {
            let text = self.text(at);
            if matches!(
                text,
                "__cdecl" | "__stdcall" | "__fastcall" | "__thiscall" | "__vectorcall"
            ) {
                self.blank(at, at + 1);
                at += 1;
                continue;
            }
            if matches!(text, "__attribute__" | "__attribute" | "__declspec")
                && self.text(at + 1) == "("
                && let Some(behind) = self.behind(at + 1)
            {
                self.blank(at, behind);
                at = behind;
                continue;
            }
            if matches!(text, "asm" | "__asm" | "__asm__") {
                let mut open = at + 1;
                while matches!(
                    self.text(open),
                    "volatile" | "__volatile__" | "goto" | "inline"
                ) {
                    open += 1;
                }
                if self.text(open) == "("
                    && let Some(behind) = self.behind(open)
                {
                    self.arguments(open, behind);
                    self.blank(at, behind);
                    at = behind;
                    continue;
                }
            }
            if starts && self.is_word(at) && !is_keywordish(text) {
                let line = |at: usize| self.tokens.get(at).map_or(u32::MAX, |token| token.line);
                let behind = (self.text(at + 1) == "(")
                    .then(|| self.behind(at + 1))
                    .flatten();
                let end = behind.unwrap_or(at + 1);
                let next = self.is_word(end);
                let alone = line(end) > line(end - 1);
                let blanks = if behind.is_some() {
                    let typed = next && (self.is_word(end + 1) || self.text(end + 1) == "*");
                    let last = end >= self.tokens.len() || self.text(end) == "}";
                    is_macro_name(text) && (alone && (next || last) || depth == 0 && typed)
                        || depth == 0
                            && (self.text(end) == ";"
                                || is_macro_like(text) && self.starts_line(at) && alone)
                } else {
                    // `BOOL` on a line of its own may be the type of the next line.
                    is_macro_name(text) && end >= self.tokens.len()
                };
                if blanks {
                    self.call(at, behind);
                    self.blank(at, end);
                    at = end;
                    continue;
                }
            }
            // `const char *FORMAT_ARG(3)` and `load(int id) {`
            if !starts
                && depth == 0
                && self.is_word(at)
                && is_macro_like(text)
                && (self.text(at - 1) == "*" || self.is_word(at - 1))
                && self.text(at + 1) == "("
                && let Some(behind) = self.behind(at + 1)
                && self.is_word(behind)
                && self.text(behind + 1) == "("
                && self.tokens[behind].line > self.tokens[at].line
            {
                self.call(at, Some(behind));
                self.blank(at, behind);
                at = behind;
                continue;
            }
            match text {
                "{" => depth += 1,
                "}" if self.ends_body(at) => depth = 0,
                "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            starts = matches!(text, ";" | "{" | "}") || self.ends_members(at);
            at += 1;
        }
    }

    /// `@end` of an Objective-C class.
    fn ends_members(&self, at: usize) -> bool {
        self.text(at) == "end" && at > 0 && self.text(at - 1) == "@"
    }

    /// Blanks `API_AVAILABLE(ios(10))` and `NS_UNAVAILABLE` behind an Objective-C method, a
    /// property or a typedef.
    fn member_annotations(&mut self) {
        self.pair();
        let mut at = 0;
        while at < self.tokens.len() {
            let line_start = at == 0 || self.tokens[at].line > self.tokens[at - 1].line;
            let method =
                line_start && matches!(self.text(at), "-" | "+") && self.text(at + 1) == "(";
            let property = self.text(at) == "property" && at > 0 && self.text(at - 1) == "@";
            let typedef = line_start && self.text(at) == "typedef";
            if !(method || property || typedef) {
                at += 1;
                continue;
            }
            let head = at;
            at += 1;
            // Names and types in front: an annotation never stands first.
            let mut words = 0_usize;
            while at < self.tokens.len() && !matches!(self.text(at), ";" | "{" | "}") {
                if self.text(at) == "("
                    && let Some(behind) = self.behind(at)
                {
                    at = behind;
                    continue;
                }
                let arguments = (self.text(at + 1) == "(")
                    .then(|| self.behind(at + 1))
                    .flatten();
                let end = arguments.unwrap_or(at + 1);
                let last = matches!(self.text(end), ";" | "{") || is_macro_name(self.text(end));
                let needed = if method || arguments.is_some() { 1 } else { 3 };
                // `a:(id)URL;`: a parameter is no annotation.
                let named = arguments.is_some() || self.is_word(at - 1);
                if words >= needed && named && is_macro_name(self.text(at)) && last {
                    self.take(RefKind::Value, at, head);
                    self.blank(at, end);
                    at = end;
                    continue;
                }
                words += usize::from(self.is_word(at));
                at += 1;
            }
        }
    }

    /// Keeps what a blanked macro call names.
    fn call(&mut self, at: usize, behind: Option<usize>) {
        self.take(RefKind::Value, at, at);
        let Some(behind) = behind else {
            return;
        };
        let arguments = self.arguments(at + 1, behind);
        let names = &mut self.rewritten.names;
        let own = names
            .iter_mut()
            .rev()
            .find(|name| name.byte == self.tokens[at].start);
        if let Some(name) = own {
            name.kind = RefKind::Call;
            name.arity = u8::try_from(arguments).unwrap_or(NO_ARITY - 1);
        }
    }

    /// Keeps the names between two parentheses and counts the arguments.
    fn arguments(&mut self, open: usize, behind: usize) -> usize {
        let mut arguments = usize::from(behind > open + 2);
        let mut depth = 0_usize;
        for inner in open + 1..behind - 1 {
            match self.text(inner) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                "," if depth == 0 => arguments += 1,
                word if self.is_word(inner)
                    && !is_keywordish(word)
                    && !matches!(self.text(inner - 1), "." | ">") =>
                {
                    let kind = if self.text(inner + 1) == "(" {
                        RefKind::Call
                    } else {
                        RefKind::Value
                    };
                    self.take(kind, inner, inner);
                }
                _ => {}
            }
        }
        arguments
    }

    /// `PRIV(copy)(int n)` and `PHP_FUNCTION(sum) {`.
    fn named_by_macros(&mut self) {
        let mut depth = 0_usize;
        for at in 0..self.tokens.len() {
            match self.text(at) {
                "{" => depth += 1,
                "}" if self.ends_body(at) => depth = 0,
                "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            // `BOOL (WINAPI *run)(void)`
            if self.text(at) == "("
                && self.is_word(at + 1)
                && self.text(at + 2) == "*"
                && self.is_word(at + 3)
                && self.text(at + 4) == ")"
                && self.text(at + 5) == "("
                && at > 0
                && self.is_word(at - 1)
            {
                self.blank(at + 1, at + 2);
            }
            if !is_macro_like(self.text(at)) || self.text(at + 1) != "(" {
                continue;
            }
            let Some(behind) = self.behind(at + 1) else {
                continue;
            };
            let after = self.text(behind);
            let single =
                behind == at + 4 && self.is_word(at + 2) && !is_keywordish(self.text(at + 2));
            let declares = depth == 0
                && matches!(after, "[" | "=" | ";")
                && at > 0
                && (self.text(at - 1) == "*"
                    || self.is_word(at - 1) && self.tokens[at - 1].line == self.tokens[at].line);
            if single && (after == "(" || declares) {
                self.take(RefKind::Value, at, at + 2);
                self.blank(at, at + 2);
                self.blank(at + 3, at + 4);
            } else if depth == 0 && matches!(after, "{" | "=") && self.starts_line(at) {
                self.defined_by_macro(at, behind);
            }
        }
    }

    fn starts_line(&self, at: usize) -> bool {
        let start = self.tokens[at].start as usize;
        start == 0 || self.source.as_bytes()[start - 1] == b'\n'
    }

    /// Rewrites `PHP_FUNCTION(sum) {` to `int         sum() {`. The name is the last argument
    /// (`METHOD(Type, name)`), or the first one when parameters follow it
    /// (`SYSCALL_DEFINE1(close, unsigned int, fd)`). `TEMPLATE(Type, option) = {` declares a
    /// variable named by the first one.
    fn defined_by_macro(&mut self, at: usize, behind: usize) {
        let first = at + 2;
        let last = behind - 1;
        let alone = |at: usize| {
            self.is_word(at)
                && !is_keywordish(self.text(at))
                && matches!(self.text(at - 1), "(" | ",")
                && matches!(self.text(at + 1), ")" | ",")
        };
        let only_names = (first..last).all(|at| alone(at) || self.text(at) == ",");
        let mut names = (first..last).filter(|&at| alone(at));
        let is_function = self.text(behind) == "{";
        let name = if only_names && is_function {
            names.next_back()
        } else {
            names.next()
        };
        let Some(name) = name.filter(|_| self.text(at).len() > 3) else {
            return;
        };
        let before = self.rewritten.names.len();
        self.call(at, Some(behind));
        let written = self.tokens[name];
        let named = self.rewritten.names[before..]
            .iter()
            .position(|name| name.byte == written.start);
        if let Some(named) = named {
            self.rewritten.names.remove(before + named);
        }
        let start = self.tokens[at].start as usize;
        let head = &self.source[start..self.tokens[last].end as usize];
        let line = self.tokens[at].line;
        // The name moves one byte to the left to make room for its parentheses.
        let (from, to) = (written.start as usize, written.end as usize);
        if self.source[start..to].contains('\n') {
            return;
        }
        let head = head.split_whitespace().collect::<Vec<_>>().join(" ");
        let text = self.source[from..to].to_owned();
        self.blank(at, behind);
        self.out[start..start + 3].copy_from_slice(b"int");
        self.out[from - 1..to - 1].copy_from_slice(text.as_bytes());
        if is_function {
            self.out[to - 1..=to].copy_from_slice(b"()");
        }
        self.rewritten.functions.push((text, line, head));
    }

    /// `STACK_OF(T) *name` and `(STACK_OF(T) *)` as one word each.
    fn macro_types(&mut self) {
        let mut depth = 0_usize;
        for at in 0..self.tokens.len() {
            match self.text(at) {
                "{" => depth += 1,
                "}" if self.ends_body(at) => depth = 0,
                "}" => depth = depth.saturating_sub(1),
                "(" if at > 0 && is_macro_name(self.text(at - 1)) && self.is_word(at + 1) => {}
                _ => continue,
            }
            if self.text(at) != "(" {
                continue;
            }
            let mut close = at + 2;
            while self.text(close) == "*" {
                close += 1;
            }
            let mut name = close + 1;
            while self.text(name) == "*" {
                name += 1;
            }
            let word = at - 1;
            let before = word.checked_sub(1).map_or(";", |before| self.text(before));
            if self.text(close) != ")"
                || name == close + 1 && before != "typedef"
                || is_type_keyword(self.text(at + 1))
            {
                continue;
            }
            let declares = self.is_word(name)
                && matches!(self.text(name + 1), ";" | "," | "=" | ")" | "[" | "(")
                && !(self.text(name + 1) == "=" && self.text(name + 2) == "=");
            let is_type = match before {
                ";" | "{" | "}" | "const" | "static" | "extern" | "typedef" => declares,
                "(" => self.text(name) == ")" || (depth == 0 && declares),
                "," => depth == 0 && (declares || matches!(self.text(name), ")" | ",")),
                // Behind a macro call without a semicolon.
                ")" => depth == 0 && declares,
                _ => false,
            };
            if !is_type {
                continue;
            }
            let start = self.tokens[word].start as usize;
            let end = self.tokens[close].end as usize;
            if self.source[start..end].contains('\n') {
                continue;
            }
            for byte in &mut self.out[start..end] {
                if !byte.is_ascii_alphanumeric() {
                    *byte = b'_';
                }
            }
            let written = String::from_utf8_lossy(&self.out[start..end]).into_owned();
            if !self
                .rewritten
                .types
                .iter()
                .any(|(word, _)| *word == written)
            {
                let original = self.source[start..end].to_owned();
                self.rewritten.types.push((written, original));
            }
            self.take(RefKind::Value, word, word);
            self.take(RefKind::Type, at + 1, word);
        }
    }

    /// Blanks the macros in the heads of declarations.
    fn heads(&mut self) {
        let mut depth = 0_usize;
        let mut starts = true;
        let mut at = 0;
        while at < self.tokens.len() {
            let text = self.text(at);
            if starts && self.is_word(at) && !is_statement(text) {
                let start = at;
                while self.is_word(at) {
                    at += 1;
                }
                self.head(start, at);
                // `int f(void) REQUIRES(lock) {`; one word alone calls or defines by macro.
                let calls_macro = is_macro_name(self.text(at - 1));
                if depth == 0 && at > start + 1 && !calls_macro {
                    while self.text(at) == "*" || self.is_word(at) {
                        at += 1;
                    }
                    while self.text(at) == "("
                        && let Some(behind) = self.behind(at)
                    {
                        at = self.annotations(behind, start);
                    }
                }
                starts = false;
                continue;
            }
            match text {
                "{" => depth += 1,
                "}" if self.ends_body(at) => depth = 0,
                "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            starts = matches!(text, ";" | "{" | "}") || self.ends_members(at);
            at += 1;
        }
    }

    /// Blanks `REQUIRES(lock) NOEXCEPT` between a parameter list and the body or semicolon.
    fn annotations(&mut self, mut at: usize, head: usize) -> usize {
        while self.is_word(at) && !is_keywordish(self.text(at)) {
            let end = match self.text(at + 1) {
                "(" => match self.behind(at + 1) {
                    Some(behind) => behind,
                    None => return at,
                },
                "{" | ";" if is_macro_name(self.text(at)) => at + 1,
                _ => return at,
            };
            if !(matches!(self.text(end), "{" | ";") || self.is_word(end)) {
                return at;
            }
            self.take(RefKind::Value, at, head);
            self.blank(at, end);
            at = end;
        }
        at
    }

    fn head(&mut self, start: usize, end: usize) {
        if end < start + 2 || !matches!(self.text(end), "*" | "(" | ";" | "=" | "[" | ",") {
            return;
        }
        let mut plain: Vec<usize> = Vec::new();
        // The last word that names a type for certain.
        let mut typed = None;
        for at in start..end {
            let word = self.text(at);
            let tagged = at > start && matches!(self.text(at - 1), "struct" | "union" | "enum");
            if is_type_keyword(word) || tagged {
                typed = Some(at);
            } else if !is_keywordish(word) && word != "typedef" && !is_ownership(word) {
                plain.push(at);
            }
        }
        let mut name = None;
        if self.text(end) != "*" {
            name = plain.pop();
        }
        if typed.is_none() {
            // The type is the last word that does not look like a macro. Between two that do,
            // `API DWORD f(void)`, only the calling conventions of Windows follow the type.
            let of_macros = |at: &usize| !is_convention(self.text(*at));
            let Some(place) = plain
                .iter()
                .rposition(|&at| !is_macro_name(self.text(at)) && !self.text(at).starts_with("__"))
                .or_else(|| plain.iter().rposition(of_macros))
            else {
                return;
            };
            typed = Some(plain.remove(place));
        }
        // `int name PROTO((int))`: the last word is no name then.
        let named = name.is_none_or(|name| !is_macro_name(self.text(name)));
        for at in plain {
            let is_macro = is_macro_name(self.text(at))
                || self.text(at).starts_with("__")
                || named && typed.is_some_and(|typed| at < typed);
            if is_macro {
                self.take(RefKind::Value, at, end);
                self.blank(at, at + 1);
            }
        }
    }
}

/// Words that open a statement, never a declaration.
fn is_statement(word: &str) -> bool {
    matches!(
        word,
        "return" | "goto" | "else" | "case" | "do" | "if" | "while" | "for" | "switch"
    )
}

/// Qualifiers of Objective-C variables, which the grammar knows; most stand behind the type.
fn is_ownership(word: &str) -> bool {
    matches!(
        word,
        "__block"
            | "__weak"
            | "__strong"
            | "__autoreleasing"
            | "__unsafe_unretained"
            | "__kindof"
            | "__unused"
            | "_Nullable"
            | "_Nonnull"
            | "_Null_unspecified"
            | "_Nullable_result"
            | "__nullable"
            | "__nonnull"
            | "__typeof"
            | "__typeof__"
    )
}

fn is_convention(word: &str) -> bool {
    matches!(
        word,
        "WINAPI" | "CALLBACK" | "APIENTRY" | "PASCAL" | "STDMETHODCALLTYPE" | "WINAPIV"
    )
}

/// `IMPLEMENT_PEM_rw`: the first part is written like a macro.
fn is_macro_like(word: &str) -> bool {
    is_macro_name(word)
        || word
            .split_once('_')
            .is_some_and(|(first, _)| is_macro_name(first))
}

fn is_macro_name(word: &str) -> bool {
    word.len() > 2
        && word.starts_with(|first: char| first.is_ascii_uppercase())
        && word
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    fn rewritten(source: &str) -> String {
        rewrite(source.as_bytes(), source.contains("@interface")).map_or_else(
            || source.to_owned(),
            |(bytes, _)| {
                assert_eq!(bytes.len(), source.len());
                let text = String::from_utf8_lossy(&bytes).into_owned();
                assert_eq!(text.lines().count(), source.lines().count());
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            },
        )
    }

    #[test]
    fn heads_that_macros_make_unreadable_become_plain_c() {
        for (source, expected) in [
            ("MEM_STATIC int f(void) {}", "int f(void) {}"),
            ("API foo_t *f(void);", "foo_t *f(void);"),
            ("API DWORD WINAPI f(void);", "DWORD f(void);"),
            ("static int WINAPI f(void);", "static int f(void);"),
            ("int f(void) REQUIRES(lock) {}", "int f(void) {}"),
            (
                "typedef BOOL (WINAPI *run)(int);",
                "typedef BOOL ( *run)(int);",
            ),
            ("STACK_OF(T) *f(void);", "STACK_OF_T_ *f(void);"),
            ("int PRIV(add)(int a);", "int add (int a);"),
            ("PHP_FUNCTION(sum) {\n}", "int sum() { }"),
            ("METHOD(Type, sum) {\n}", "int sum() { }"),
            ("SYSCALL_DEFINE1(sum, int, a) {\n}", "int sum() { }"),
            ("DEFINE_LIST(T)\nint a;", "int a;"),
            ("__attribute__((cold)) int f(void);", "int f(void);"),
            (
                "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint a;\n#ifdef __cplusplus\n}\n#endif",
                "#ifdef __cplusplus #endif int a; #ifdef __cplusplus #endif",
            ),
        ] {
            assert_eq!(rewritten(source), expected, "{source}");
        }
    }

    #[test]
    fn annotations_behind_members_become_blanks() {
        for (member, expected) in [
            (
                "- (void)run:(int)a API_AVAILABLE(ios(10), macosx(10.12));",
                "- (void)run:(int)a ;",
            ),
            (
                "- (instancetype)init NS_UNAVAILABLE;",
                "- (instancetype)init ;",
            ),
            (
                "@property (weak) Task *task API_AVAILABLE(ios(10));",
                "@property (weak) Task *task ;",
            ),
            ("- (NSData *)SHA256;", "- (NSData *)SHA256;"),
            ("- (void)a:(id)URL;", "- (void)a:(id)URL;"),
            (
                "@property (copy) NSInteger ID;",
                "@property (copy) NSInteger ID;",
            ),
        ] {
            let source = format!("@interface A\n{member}\n@end\nMEM_STATIC int f(void);\n");
            let expected = format!("@interface A {expected} @end int f(void);");
            assert_eq!(rewritten(&source), expected);
        }
    }

    #[test]
    fn plain_c_stays_as_it_is() {
        for source in [
            "static BOOL f(void);",
            "BOOL\nf(void) { return MAX(a) * b; }",
            "int name PROTO((int a));",
            "void f(void) { x = SIZE(a) * b; LOG(a); g(MAX(b) * c); return API; }",
            "typedef struct { int a; } T, *P;",
            "int f(a) int a; { FOREACH(x) { g(x); } }",
            "void f(void) { __block BOOL done = NO; __weak Task *task = nil; }",
            "id _Nullable load(id key);",
            // One brace of the pair stays, so both do.
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint a;",
        ] {
            assert_eq!(rewritten(source), source, "{source}");
        }
    }

    #[test]
    fn objective_cpp_stays_as_it_is() {
        for line in [
            "using namespace std;",
            "namespace a { int b; }",
            "a::Row *row;",
        ] {
            let source = format!("@interface A\n@end\n{line}\nMEM_STATIC int f(void);\n");
            assert!(rewrite(source.as_bytes(), true).is_none(), "{line}");
        }
    }

    #[test]
    fn cut_off_files_are_read_to_the_end() {
        let source = "#ifdef __cplusplus\nextern \"C\" {\n#endif\nAPI int PRIV(a)(STACK_OF(T) *x) \
                      REQUIRES(l) { asm volatile (\"\" : \"r\"(a)); }\nPHP_FUNCTION(sum) {}\n";
        for end in 0..source.len() {
            if let Some((bytes, _)) = rewrite(&source.as_bytes()[..end], true) {
                assert_eq!(bytes.len(), end);
            }
        }
    }
}
