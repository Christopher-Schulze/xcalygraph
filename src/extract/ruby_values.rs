//! Ruby values: what a method gives back by its last expression, and what a local, an instance
//! variable, an `attr_reader` and an RSpec `let` hold: `res = MockRequest.new(app).get("/")`.

use super::constant_reads::{Scopes, line_symbol, value};
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, RefKind, SymKind,
};
use crate::domain::hash::{FastMap, FastSet};

struct Words<'t> {
    words: TokenText<'t>,
    /// The constant of the outermost `describe`, which RSpec calls `described_class`.
    described: Option<String>,
}

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.words
    }
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let tokens: Vec<Token> = Lexer::new_rb(source.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let mut words = Words {
        words: TokenText {
            text: source,
            tokens,
        },
        described: None,
    };
    words.described = (0..words.tokens.len())
        .find(|&at| words.at(at) == "describe" && !words.at(at + 1).starts_with(['"', '\'']))
        .and_then(|at| words.path(at + 1 + usize::from(words.at(at + 1) == "(")))
        .map(|(path, _)| path)
        .filter(|path| is_constant(path));
    // `module Shop # What the shop does ..`: the comment on the next line is no part of the head.
    for symbol in &mut facts.symbols {
        if let Some((head, _)) = symbol.signature.split_once(" # ")
            && !head.contains(['"', '\''])
        {
            symbol.signature = head.into();
        }
    }
    let scopes = Scopes::new(spans);
    words.hidden(&scopes, facts);
    words.calls(facts);
    words.defined_methods(&scopes, facts);
    words.supers(&scopes, facts);
    words.symbols(&scopes, facts);
    words.mixins(&scopes, facts);
    words.receivers(&scopes, facts);
    words.results(spans, facts);
    words.assignments(&scopes, facts);
}

fn is_constant(path: &str) -> bool {
    path.split("::")
        .all(|name| name.starts_with(|ch: char| ch.is_ascii_uppercase()))
}

/// `Row` of `Row.new()`; the call or the value for anything else.
fn type_of(path: &str) -> String {
    if let Some(class) = path
        .strip_suffix(".new()")
        .filter(|class| is_constant(class))
    {
        return class.to_owned();
    }
    if path.ends_with("()") {
        path.to_owned()
    } else {
        format!("{}{path}", facts::TYPEOF_PREFIX)
    }
}

impl Words<'_> {
    fn ends_statement(&self, index: usize) -> bool {
        index >= self.tokens.len()
            || matches!(
                self.at(index),
                "\n" | ";" | "}" | ")" | "end" | "if" | "unless" | "rescue" | "while" | "until"
            )
    }

    fn starts_statement(&self, index: usize) -> bool {
        index == 0
            || matches!(
                self.at(index - 1),
                "\n" | ";" | "{" | "(" | "|" | "then" | "do" | "else" | "begin" | "ensure"
            )
    }

    /// The names and calls of the expression at `start` without arguments, if it is nothing but
    /// such a path, and the index behind it.
    fn path(&self, start: usize) -> Option<(String, usize)> {
        let mut index = start;
        let mut path = String::new();
        if self.at(index) == ":" && self.at(index + 1) == ":" {
            index += 2;
        }
        loop {
            if !self.is_word(index) {
                return None;
            }
            let name = self.at(index);
            match name {
                "nil" | "true" | "false" | "not" | "if" | "unless" | "case" | "begin" | "while"
                | "lambda" | "proc" | "yield" | "super" | "return" | "raise" | "def" | "class"
                | "end" => return None,
                "described_class" if path.is_empty() => path.push_str(self.described.as_ref()?),
                _ => path.push_str(name),
            }
            index += 1;
            if self.at(index) == "(" && self.joined(index - 1) {
                index = self.behind(index)?;
                path.push_str("()");
            } else if self.takes_arguments(index) {
                // `Row.new app, 1` takes the rest of the line.
                while !self.ends_statement(index) && self.at(index) != "do" {
                    index = match self.at(index) {
                        "(" | "[" | "{" => self.behind(index)?,
                        _ => index + 1,
                    };
                }
                path.push_str("()");
            } else if path.ends_with(".new") {
                path.push_str("()");
            }
            if self.at(index) == "{" && path.ends_with("()") {
                index = self.behind(index)?;
            }
            if self.at(index) == "do" {
                // The block runs to its `end`; nothing is read behind it.
                return Some((path, index));
            }
            let mut next = index;
            while self.at(next) == "\n" {
                next += 1;
            }
            if self.at(next) == "&" && self.at(next + 1) == "." {
                next += 1;
            }
            if self.at(next) == "." && self.at(next + 1) != "." {
                path.push('.');
                index = next + 1;
                while self.at(index) == "\n" {
                    index += 1;
                }
            } else if self.at(index) == ":" && self.at(index + 1) == ":" && self.is_word(index + 2)
            {
                path.push_str("::");
                index += 2;
            } else {
                return Some((path, index));
            }
        }
    }

    /// Whether an argument without brackets follows: `Row.new app`.
    fn takes_arguments(&self, index: usize) -> bool {
        if self.joined(index - 1) || self.ends_statement(index) {
            return false;
        }
        match self.tokens.get(index).map(|token| token.kind) {
            Some(Tok::Word) => !matches!(self.at(index), "and" | "or" | "do" | "then" | "in"),
            Some(Tok::Str | Tok::RawStr | Tok::Number) => true,
            // `:name`, `*rows`, `&block` and `[1]` stand apart from the name and before a word.
            _ => {
                matches!(self.at(index), ":" | "*" | "&" | "[" | "@" | "-")
                    && self.joined(index)
                    && self.at(index + 1) != "="
            }
        }
    }

    /// The type of a whole expression at `start`.
    fn value(&self, start: usize) -> Option<String> {
        let (path, end) = self.path(start)?;
        (self.ends_statement(end) || self.at(end) == "do").then(|| type_of(&path))
    }

    /// Rails calls the public methods of a controller only: `private` alone, before a method or
    /// before names takes the others out.
    fn hidden(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut closed: Vec<Option<u32>> = Vec::new();
        for at in 0..self.tokens.len() {
            let token = self.tokens[at];
            let scope = scopes.at(token.start as usize);
            let hides = match self.at(at) {
                "private" | "protected" => true,
                "public" => false,
                "def" => {
                    let method = scope.and_then(|scope| facts.symbols.get_mut(scope as usize));
                    if let Some(method) = method
                        && closed.contains(&method.parent)
                    {
                        method.flags &= !facts::FLAG_ENTRY;
                    }
                    continue;
                }
                _ => continue,
            };
            let before = at.checked_sub(1).map_or("", |at| self.at(at));
            if before == "." || before == ":" {
                continue;
            }
            // `private def load`, `private :load, :check`
            let named: Vec<&str> = (at + 1..self.tokens.len())
                .take_while(|&at| self.tokens[at].line == token.line)
                .map(|at| self.at(at).trim_start_matches(':'))
                .filter(|word| !word.trim_matches([';', '\n']).is_empty())
                .collect();
            if named.is_empty() {
                closed.retain(|known| *known != scope);
                if hides {
                    closed.push(scope);
                }
                continue;
            }
            if !hides {
                continue;
            }
            for method in &mut facts.symbols {
                if method.parent == scope && named.contains(&&*method.name) {
                    method.flags &= !facts::FLAG_ENTRY;
                }
            }
        }
    }

    /// Calls as Ruby reads them: `row.etag = 1` calls `etag=`, `request.GET` is no constant, and
    /// a block or several `key => value` are no arguments of their own.
    fn calls(&self, facts: &mut Facts) {
        let mut setters = Vec::new();
        let mut made = Vec::new();
        for reference in &mut facts.refs {
            if !matches!(reference.kind, RefKind::Call | RefKind::Type) {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            if self.at(at) != reference.name.as_str() {
                continue;
            }
            // `Shop::Row.new(1)` calls `Row`, as `Row(1)` and `new Row(1)` do elsewhere.
            if reference.name == "new"
                && let Some(class) = &reference.qualifier
                && is_constant(class)
                && at > 1
            {
                let class = class.to_string();
                let (space, name) = match class.rsplit_once("::") {
                    Some((space, name)) => (Some(space), name),
                    None => (None, class.as_str()),
                };
                if self.at(at - 2) == name {
                    made.push(self.tokens[at - 2].start);
                    reference.name = name.into();
                    reference.qualifier = space.map(Into::into);
                    reference.byte = self.tokens[at - 2].start;
                    if let Some(given) = self.given(at + 1) {
                        reference.arity = given;
                    }
                }
                continue;
            }
            // `Row.new.sell` without brackets makes a row as well.
            if let Some(receiver) = &reference.qualifier
                && (receiver.ends_with(".new") || receiver.contains(".new."))
            {
                let mut made = receiver.replace(".new.", ".new().");
                if made.ends_with(".new") {
                    made.push_str("()");
                }
                reference.qualifier = Some(made.into());
            }
            let dotted = at > 1 && self.at(at - 1) == "." && self.at(at - 2) != ".";
            if reference.kind == RefKind::Type {
                if dotted && let Some(receiver) = self.receiver(at - 1) {
                    reference.kind = RefKind::Call;
                    reference.qualifier = Some(receiver.into());
                    reference.arity = NO_ARITY;
                }
                continue;
            }
            if dotted && self.at(at + 1) == "=" && !matches!(self.at(at + 2), "=" | "~" | ">") {
                reference.name = format!("{}=", reference.name).into();
                reference.arity = 1;
                continue;
            }
            // `source.pos += 1` reads `pos` and calls `pos=`.
            let operator = match self.at(at + 1) {
                "+" | "-" | "*" | "/" | "%" if self.joined(at + 1) => 1,
                "|" | "&" | "<" if self.at(at + 2) == self.at(at + 1) => 2,
                _ => 0,
            };
            if dotted && operator > 0 && self.at(at + 1 + operator) == "=" {
                let mut setter = reference.clone();
                setter.name = format!("{}=", reference.name).into();
                setter.arity = 1;
                setters.push(setter);
            }
            if reference.arity != NO_ARITY
                && let Some(given) = self.given(at + 1)
            {
                reference.arity = given;
            }
        }
        facts.refs.extend(setters);
        made.sort_unstable();
        facts.refs.retain(|reference| {
            reference.kind != RefKind::Type || made.binary_search(&reference.byte).is_err()
        });
    }

    /// A method named by a symbol: `row.send(:check)`, `method(:check)` and the callbacks of a class
    /// body, `before_action :login, if: :guest?`.
    fn symbols(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            let word = self.at(at);
            let sends = matches!(word, "send" | "public_send" | "__send__" | "method")
                && self.at(at + 1) == "("
                && self.at(at + 2) == ":"
                && self.is_word(at + 3)
                && matches!(self.at(at + 4), ")" | ",");
            if sends {
                let dotted = at > 0 && self.at(at - 1) == ".";
                let receiver = if dotted {
                    match self.receiver(at - 1) {
                        Some("self") => None,
                        Some(receiver) => Some(receiver),
                        None => continue,
                    }
                } else {
                    None
                };
                let token = self.tokens[at + 3];
                let scope = scopes.at(token.start as usize);
                let mut call = value(self.at(at + 3), receiver, scope, token.line, token.start);
                call.kind = RefKind::Call;
                facts.refs.push(call);
                continue;
            }
            let callback = ["before_", "after_", "around_", "skip_"]
                .iter()
                .any(|prefix| word.starts_with(prefix))
                || matches!(
                    word,
                    "validate" | "rescue_from" | "helper_method" | "set_callback"
                );
            if !callback || !self.is_word(at) || !self.starts_statement(at) {
                continue;
            }
            let scope = scopes.at(self.tokens[at].start as usize);
            let in_body = scope.is_some_and(|scope| facts.symbols[scope as usize].kind().is_type());
            if !in_body {
                continue;
            }
            let mut index = at + 1;
            while index < self.tokens.len() && !matches!(self.at(index), ";" | "do" | "{") {
                if self.at(index) == "\n" && self.at(index - 1) != "," {
                    break;
                }
                // `:login` behind a space, not the end of `if:`.
                if self.at(index) == ":" && self.is_word(index + 1) && !self.joined(index - 1) {
                    let token = self.tokens[index + 1];
                    facts.refs.push(value(
                        self.at(index + 1),
                        None,
                        scope,
                        token.line,
                        token.start,
                    ));
                    index += 1;
                }
                index += 1;
            }
        }
    }

    /// `include Shop::Helpers`; a plain name comes from the parsers.
    fn mixins(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "include" | "extend" | "prepend")
                || !self.starts_statement(at)
            {
                continue;
            }
            let mut index = at + 1 + usize::from(self.at(at + 1) == "(");
            while let Some((path, end)) = self.path(index) {
                if !is_constant(&path) {
                    break;
                }
                if let Some((qualifier, name)) = path.rsplit_once("::") {
                    let token = self.tokens[end - 1];
                    let scope = scopes.at(self.tokens[at].start as usize);
                    let mut mixin = value(name, Some(qualifier), scope, token.line, token.start);
                    mixin.kind = RefKind::Implement;
                    facts.refs.push(mixin);
                }
                if self.at(end) != "," {
                    break;
                }
                index = end + 1;
            }
        }
    }

    /// `template.result(x)` where `template` is no local calls the method `template`.
    fn receivers(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut locals: FastSet<(Option<u32>, &str)> = FastSet::default();
        let mut heads: Vec<(Option<u32>, usize)> = Vec::new();
        for at in 0..self.tokens.len() {
            if !self.is_word(at)
                || !self
                    .at(at)
                    .starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_')
            {
                continue;
            }
            let before = at.checked_sub(1).map_or("\n", |before| self.at(before));
            let next = self.at(at + 1);
            let scope = scopes.at(self.tokens[at].start as usize);
            let call =
                next == "." && self.at(at + 2) != "." || next == "&" && self.at(at + 2) == ".";
            if call {
                if !matches!(before, "." | ":" | "self") && self.at(at) != "self" {
                    heads.push((scope, at));
                }
            } else if matches!(
                before,
                "|" | "," | "(" | "*" | "&" | "for" | "=" | "\n" | ";" | "def"
            ) || next == "="
                || matches!(next, "," | "|" | ")")
            {
                // Assigned, a parameter, or at least written like one.
                locals.insert((scope, self.at(at)));
            }
        }
        let known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        for (scope, at) in heads {
            let token = self.tokens[at];
            if !locals.contains(&(scope, self.at(at))) && !known.contains(&token.start) {
                facts
                    .refs
                    .push(value(self.at(at), None, scope, token.line, token.start));
            }
        }
    }

    /// `define_method(:open) { .. }` and `define_singleton_method(:open)` declare a method.
    fn defined_methods(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "define_method" | "define_singleton_method")
                || at > 0 && self.at(at - 1) == "."
            {
                continue;
            }
            let name = at + 1 + usize::from(self.at(at + 1) == "(");
            if self.at(name) != ":" || !self.is_word(name + 1) {
                continue;
            }
            let start = self.tokens[at].start as usize;
            let parent = self.class_at(scopes, start, facts);
            let mut symbol = line_symbol(
                self.text,
                SymKind::Method,
                self.at(name + 1),
                start,
                self.tokens[at].line,
                '#',
            );
            symbol.exported = true;
            symbol.parent = parent;
            if let Some(parent) = parent {
                symbol.owner = facts.symbols[parent as usize].name;
            }
            facts.symbols.push(symbol);
        }
    }

    /// `super` calls the method of the same name above.
    fn supers(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if self.at(at) != "super"
                || at > 0 && matches!(self.at(at - 1), "." | ":")
                || self.at(at + 1) == ":" && self.joined(at)
            {
                continue;
            }
            let token = self.tokens[at];
            let Some(scope) = scopes.at(token.start as usize) else {
                continue;
            };
            let method = &facts.symbols[scope as usize];
            if !method.kind().is_callable() {
                continue;
            }
            let mut call = value(
                method.name.as_str(),
                Some("super"),
                Some(scope),
                token.line,
                token.start,
            );
            call.kind = RefKind::Call;
            facts.refs.push(call);
        }
    }

    /// The text of the expression that ends in front of the dot at `dot`.
    fn receiver(&self, dot: usize) -> Option<&str> {
        let first = self.receiver_start(dot)?;
        let (from, to) = (self.tokens[first].start, self.tokens[dot - 1].end);
        Some(&self.text[from as usize..to as usize])
    }

    fn receiver_start(&self, dot: usize) -> Option<usize> {
        let mut first = dot;
        loop {
            let mut at = first.checked_sub(1)?;
            while matches!(self.at(at), ")" | "]") {
                let mut depth = 0_usize;
                loop {
                    match self.at(at) {
                        ")" | "]" | "}" => depth += 1,
                        "(" | "[" | "{" => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    at = at.checked_sub(1)?;
                }
                at = at.checked_sub(1)?;
            }
            if !self.is_word(at) {
                return None;
            }
            first = at;
            if at > 1 && self.at(at - 1) == "." {
                first = at - 1;
            } else if at > 2 && self.at(at - 1) == ":" && self.at(at - 2) == ":" {
                first = at - 2;
            } else {
                return Some(first);
            }
        }
    }

    /// The number of arguments behind a name: in brackets, else to the end of the statement.
    fn given(&self, start: usize) -> Option<u8> {
        let brackets = self.at(start) == "(" && self.joined(start - 1);
        let mut at = start + usize::from(brackets);
        let (mut count, mut hash, mut item) = (0_u8, false, at);
        loop {
            let end = if brackets {
                self.at(at) == ")" || at >= self.tokens.len()
            } else {
                self.ends_statement(at) || self.at(at) == "do"
            };
            if end || self.at(at) == "," {
                let first = (item..at).find(|&index| self.at(index) != "\n");
                if let Some(first) = first {
                    let pair = (first..at).any(|index| {
                        self.at(index) == "=" && self.at(index + 1) == ">"
                            || index == first
                                && self.at(index + 1) == ":"
                                && self.joined(index)
                                && self.at(index + 2) != ":"
                    });
                    let splat = self.at(first) == "*" || self.at(first) == ".";
                    if splat && self.at(first + 1) != "*" {
                        return Some(NO_ARITY);
                    }
                    if pair || splat {
                        count += u8::from(!hash);
                        hash = true;
                    } else if self.at(first) != "&" {
                        count = count.saturating_add(1);
                    }
                }
                if end {
                    return Some(count);
                }
                item = at + 1;
            }
            at = match self.at(at) {
                "(" | "[" | "{" => self.behind(at)?,
                "\n" if !brackets => return Some(count),
                _ => at + 1,
            };
        }
    }

    /// A method gives back its last expression and what it returns before.
    fn results(&self, spans: &Spans, facts: &mut Facts) {
        for (index, &(start, end)) in spans.iter().enumerate() {
            let Some(symbol) = facts.symbols.get(index) else {
                break;
            };
            if !symbol.kind().is_callable()
                || symbol.name.ends_with(['?', '='])
                || symbol.name.as_str() == "initialize"
            {
                continue;
            }
            let from = self
                .tokens
                .partition_point(|token| (token.start as usize) < start);
            let to = self
                .tokens
                .partition_point(|token| (token.end as usize) <= end);
            if self.at(from) != "def" || to < from + 3 {
                continue;
            }
            let scope = u32::try_from(index).ok();
            // `yield Row.new` hands a row to the block of the caller.
            let handed = (from..to)
                .find(|&at| self.at(at) == "yield")
                .and_then(|at| {
                    let value = at + 1 + usize::from(self.at(at + 1) == "(");
                    if self.at(value) == "self" {
                        Some("self".to_owned())
                    } else {
                        let (path, end) = self.path(value)?;
                        (self.ends_statement(end) || self.at(end) == ",").then(|| type_of(&path))
                    }
                });
            if let Some(handed) = handed {
                facts.bindings.push(Binding {
                    scope,
                    name: "yield".into(),
                    type_name: handed.into(),
                    line: symbol.line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: false,
                });
            }
            let Some(result) = self.result(from, to) else {
                continue;
            };
            facts.bindings.push(Binding {
                scope,
                name: String::new().into(),
                type_name: result.into(),
                line: symbol.line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
        }
    }

    fn result(&self, from: usize, to: usize) -> Option<String> {
        // `def self.open(path)`
        let mut body = from + 2;
        if self.at(body) == "." {
            body += 2;
        }
        if self.at(body) == "(" {
            body = self.behind(body)?;
        }
        if self.at(body) == "=" {
            return self.value(body + 1);
        }
        let mut last = to - 1;
        if self.at(last) != "end" {
            return None;
        }
        // What `ensure` and `rescue` of the method do is not its result.
        let column = |at: usize| {
            let start = self.tokens[at].start as usize;
            start - self.text[..start].rfind('\n').map_or(0, |end| end + 1)
        };
        if let Some(clause) = (body..last).find(|&at| {
            matches!(self.at(at), "ensure" | "rescue" | "else")
                && self.at(at - 1) == "\n"
                && column(at) == column(from)
        }) {
            last = clause;
        }
        while last > body && matches!(self.at(last - 1), "\n" | ";") {
            last -= 1;
        }
        // The start of the last statement; a chain goes on behind a line that ends or begins
        // with a dot, a bracket stays open.
        let (mut start, mut depth) = (last, 0_usize);
        while start > body {
            match self.at(start - 1) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => depth = depth.checked_sub(1)?,
                "\n" | ";" if depth == 0 => {
                    let goes_on = matches!(self.at(start), "." | "&")
                        || matches!(self.at(start.saturating_sub(2)), "." | "," | "\\");
                    if !goes_on {
                        break;
                    }
                }
                _ => {}
            }
            start -= 1;
        }
        if start == body
            && self.at(start) != "\n"
            && !matches!(self.at(start.saturating_sub(1)), ";" | ")")
        {
            // `def rows a, b` without brackets.
            return None;
        }
        if self.at(start) == "return" {
            start += 1;
        } else if self.at(start + 1) == "=" && !matches!(self.at(start + 2), "=" | "~" | ">") {
            start += 2;
        } else if self.at(start + 1) == "|"
            && self.at(start + 2) == "|"
            && self.at(start + 3) == "="
        {
            start += 4;
        }
        let result = if self.at(start) == "self" && start + 1 >= last {
            "self".to_owned()
        } else {
            self.value(start)?
        };
        // Every other way out has to say the same.
        for at in body..start {
            if self.at(at) == "return"
                && !self.ends_statement(at + 1)
                && self.at(at + 1) != "nil"
                && self.value(at + 1).as_deref() != Some(result.as_str())
            {
                return None;
            }
        }
        Some(result)
    }

    fn assignments(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        // Instance variables of a class: one type, whatever method sets it.
        let mut held: FastMap<(u32, &str), Option<String>> = FastMap::default();
        let mut readers: Vec<(u32, &str)> = Vec::new();
        let mut found: Vec<Binding> = Vec::new();
        for at in 0..self.tokens.len() {
            let word = self.at(at);
            if matches!(word, "let" | "let!" | "subject" | "subject!")
                && self.at(at + 1) == "("
                && self.at(at + 2) == ":"
                && self.at(at + 4) == ")"
                && self.at(at + 5) == "{"
            {
                if let Some((path, end)) = self.path(at + 6)
                    && self.at(end) == "}"
                {
                    found.push(self.binding(scopes, at + 3, type_of(&path), false, None));
                }
                continue;
            }
            if word == "|"
                && at > 0
                && matches!(self.at(at - 1), "do" | "{")
                && self.is_word(at + 1)
                && matches!(self.at(at + 2), "|" | ",")
            {
                if let Some(given) = self.block_value(at - 1) {
                    found.push(self.binding(scopes, at + 1, given, false, None));
                }
                continue;
            }
            if !self.is_word(at) || !self.starts_statement(at) {
                continue;
            }
            let start = self.tokens[at].start as usize;
            if matches!(word, "attr_reader" | "attr_accessor") {
                if let Some(class) = self.class_at(scopes, start, facts) {
                    let mut name = at + 1 + usize::from(self.at(at + 1) == "(");
                    while self.at(name) == ":" && self.is_word(name + 1) {
                        readers.push((class, self.at(name + 1)));
                        name += 2;
                        while matches!(self.at(name), "," | "\n") {
                            name += 1;
                        }
                    }
                }
                continue;
            }
            let value = if self.at(at + 1) == "=" && !matches!(self.at(at + 2), "=" | "~" | ">") {
                at + 2
            } else if self.at(at + 1) == "|" && self.at(at + 2) == "|" && self.at(at + 3) == "=" {
                at + 4
            } else {
                continue;
            };
            if self.at(value) == "nil" {
                continue;
            }
            let written = self.value(value);
            if word.starts_with('@') {
                if let Some(class) = self.class_at(scopes, start, facts) {
                    // A path that begins with a local of the method means nothing outside of it.
                    let written = written
                        .filter(|written| written.starts_with(|ch: char| ch.is_ascii_uppercase()));
                    held.entry((class, word))
                        .and_modify(|known| {
                            if *known != written {
                                *known = None;
                            }
                        })
                        .or_insert(written);
                    continue;
                }
                if let Some(written) = written {
                    let mut binding = self.binding(scopes, at, written, false, None);
                    // Blocks of a test share their object.
                    binding.scope = None;
                    found.push(binding);
                }
            } else if let Some(written) = written
                && !word.starts_with(|ch: char| ch.is_ascii_uppercase())
            {
                found.push(self.binding(scopes, at, written, false, None));
            }
        }
        for binding in found {
            let known = facts
                .bindings
                .iter()
                .any(|known| known.name == binding.name && known.line == binding.line);
            if !known {
                facts.bindings.push(binding);
            }
        }
        let mut held: Vec<_> = held.into_iter().collect();
        held.sort_unstable();
        for ((class, name), written) in held {
            let Some(written) = written else {
                continue;
            };
            facts.bindings.push(Binding {
                scope: Some(class),
                name: name.into(),
                type_name: written.as_str().into(),
                line: facts.symbols[class as usize].line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: false,
            });
            if is_constant(&written)
                && readers.iter().any(|&(owner, reader)| {
                    owner == class && name.strip_prefix('@') == Some(reader)
                })
            {
                add_field(facts, class, &name[1..], written);
            }
        }
    }

    /// What the method in front of the block at `open` hands to it.
    fn block_value(&self, open: usize) -> Option<String> {
        let path = if self.at(open) == "do" {
            let mut start = open;
            while start > 0 && !self.starts_statement(start) {
                start -= 1;
                while matches!(self.at(start), ")" | "]" | "}") && start > 0 {
                    // Back over a closed bracket.
                    let mut depth = 0_usize;
                    loop {
                        match self.at(start) {
                            ")" | "]" | "}" => depth += 1,
                            "(" | "[" | "{" => depth -= 1,
                            _ => {}
                        }
                        if depth == 0 || start == 0 {
                            break;
                        }
                        start -= 1;
                    }
                }
            }
            if self.at(start + 1) == "=" {
                start += 2;
            }
            let (path, end) = self.path(start)?;
            if end != open {
                return None;
            }
            path
        } else {
            let first = self.receiver_start(open)?;
            // The path reads over the block, so it ends in front of it.
            let mut path = String::new();
            let mut at = first;
            while at < open {
                match self.at(at) {
                    "(" => {
                        at = self.behind(at)?;
                        path.push_str("()");
                        continue;
                    }
                    "[" => return None,
                    text => path.push_str(text),
                }
                at += 1;
            }
            path
        };
        let path = path.strip_suffix("()").unwrap_or(&path);
        if let Some(class) = path.strip_suffix(".new").filter(|class| is_constant(class)) {
            return Some(class.to_owned());
        }
        if let Some(value) = path.strip_suffix(".tap") {
            return Some(type_of(value));
        }
        Some(format!("{}{path}()", facts::YIELD_PREFIX))
    }

    fn class_at(&self, scopes: &Scopes<'_>, byte: usize, facts: &Facts) -> Option<u32> {
        let mut scope = scopes.at(byte)?;
        while !facts.symbols[scope as usize].kind().is_type() {
            scope = facts.symbols[scope as usize].parent?;
        }
        Some(scope)
    }
}

fn add_field(facts: &mut Facts, owner: u32, name: &str, written: String) {
    let at = match facts.fields.iter().position(|group| group.owner == owner) {
        Some(at) => at,
        None => {
            facts.fields.push(Fields {
                owner,
                names: Vec::new(),
                types: Vec::new(),
            });
            facts.fields.len() - 1
        }
    };
    facts.fields[at]
        .names
        .push(FieldName::Text(name.to_owned()));
    facts.fields[at].types.push(written);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> Vec<String> {
        let mut facts = Facts::default();
        add(code, &Vec::new(), &mut facts);
        facts
            .bindings
            .iter()
            .map(|binding| format!("{} {}", binding.name, binding.type_name))
            .collect()
    }

    #[test]
    fn assignments_tell_what_a_name_holds() {
        for (code, expected) in [
            ("a = Shop::Row.new(1)\n", &["a Shop::Row"][..]),
            ("a = Row.new b, 1\n", &["a Row"]),
            ("a = Row.new { |x| x }\n", &["a Row", "x Row"]),
            ("a = Row.new do |x|\n", &["a Row", "x Row"]),
            ("a = Row.new(1).load(\"/\")\n", &["a Row.new().load()"]),
            ("a = b.load\n", &["a typeof:b.load"]),
            ("a = Row.new\n  .load(1)\n", &["a Row.new().load()"]),
            ("@a ||= Row.new\n", &["@a Row"]),
            ("a = b + 1\n", &[]),
            ("a = b || Row.new\n", &[]),
            ("a = b ? 1 : 2\n", &[]),
            ("a == Row.new\n", &[]),
            ("a = nil\n", &[]),
            ("open 1 do |a|\n", &["a yield:open()"]),
            ("x.open(1) { |a, b| 1 }\n", &["a yield:x.open()"]),
            ("Row.new(1) { |a| 1 }\n", &["a Row"]),
            (
                "describe Shop::Row do\n  let(:a) { described_class.new(1) }\nend\n",
                &["a Shop::Row"],
            ),
        ] {
            assert_eq!(read(code), expected, "{code}");
        }
    }

    #[test]
    fn cut_code_ends() {
        let code = "class A\n  attr_reader :b\n  def c(d) = E.new(d)\n  def f(*g, &h)\n    @b ||= E::F.new g, h do |i|\n      return self if i&.j\n    end\n    x = %w[a b].k(\"#{l}\")\n    m\n      .n { o }\n  end\nend\n";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
