//! What the readers of registrations share: the tokens of a file, the routers that its names
//! mean, and the operations that it declares (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::Tok;
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts, adopt};
use crate::domain::facts::Facts;
use crate::domain::hash::FastMap;
use std::ops::Range;

pub(super) struct RouteReader<'t, 'f> {
    pub(super) words: &'f Paired<'t>,
    pub(super) scopes: Scopes<'f>,
    /// Routers and commands by the function around them and their name.
    known: FastMap<(Option<u32>, &'t str), String>,
    pub(super) parts: Parts,
    pub(super) facts: &'f mut Facts,
    made: usize,
}

impl<'t, 'f> RouteReader<'t, 'f> {
    pub(super) fn new(words: &'f Paired<'t>, spans: &'f Spans, facts: &'f mut Facts) -> Self {
        Self {
            words,
            scopes: Scopes::new(spans),
            known: FastMap::default(),
            parts: Parts::default(),
            facts,
            made: 0,
        }
    }

    pub(super) fn store(self) {
        self.parts.store(self.facts);
    }

    /// The symbol around a token that `is` accepts.
    fn around(&self, at: usize, is: impl Fn(crate::domain::facts::SymKind) -> bool) -> Option<u32> {
        let mut scope = self.scopes.at(self.words.start(at));
        while let Some(symbol) = scope {
            let own = &self.facts.symbols[symbol as usize];
            if is(own.kind()) {
                return scope;
            }
            scope = own.parent;
        }
        None
    }

    pub(super) fn function(&self, at: usize) -> Option<u32> {
        self.around(at, |kind| kind.is_callable())
    }

    pub(super) fn class(&self, at: usize) -> Option<u32> {
        self.around(at, |kind| kind.is_type())
    }

    /// A holder that no name of the source means; `#` stands in none.
    pub(super) fn nameless(&mut self) -> String {
        self.made += 1;
        format!("#r{}", self.made)
    }

    /// From here on the name at `at` means `holder`.
    pub(super) fn declare(&mut self, at: usize, holder: &str) {
        let key = (self.function(at), self.words.at(at));
        self.known.insert(key, holder.to_owned());
    }

    /// The router that a word means: of the function around it, else of the file.
    pub(super) fn router(&self, at: usize) -> Option<String> {
        if !self.words.is_word(at) || self.words.before(at, 1) == "." {
            return None;
        }
        let name = self.words.at(at);
        let mut scope = self.function(at);
        loop {
            if let Some(known) = self.known.get(&(scope, name)) {
                return Some(known.clone());
            }
            scope = self.facts.symbols[scope? as usize].parent;
        }
    }

    /// The text of a literal in which nothing is computed.
    pub(super) fn text(&self, at: usize) -> Option<&'t str> {
        let token = self.words.tokens.get(at)?;
        if !matches!(token.kind, Tok::Str | Tok::Rune | Tok::RawStr) {
            return None;
        }
        let text = self.words.at(at);
        let inner = text.trim_matches(['"', '\'', '`']);
        let whole = text.len() == inner.len() + 2 || text.len() == inner.len() + 6;
        (whole && !inner.contains(['$', '\\', '\n'])).then_some(inner)
    }

    /// The last word of the dotted name that starts at a word.
    pub(super) fn name_end(&self, at: usize) -> usize {
        let mut end = at;
        while self.words.at(end + 1) == "." && self.words.is_word(end + 2) {
            end += 2;
        }
        end
    }

    /// The dotted name that starts at a word.
    pub(super) fn named(&self, at: usize) -> Named {
        Named {
            path: (at..=self.name_end(at))
                .map(|at| self.words.at(at))
                .collect(),
            scope: self.scopes.at(self.words.start(at)),
            line: self.words.line(at),
        }
    }

    /// Declares an operation whose code stands at bytes, for sources that no tokens are read of.
    pub(super) fn register_bytes(&mut self, made: Operation<'_>, code: Range<usize>, at: usize) {
        let around = self.scopes.at(at);
        let symbol = self.parts.operation(self.facts, made);
        adopt(
            self.facts,
            symbol,
            code.start as u32..code.end as u32,
            around,
        );
    }

    /// Declares an operation at the tokens `call`; what `code` uses belongs to it.
    pub(super) fn register(
        &mut self,
        made: Operation<'_>,
        code: Option<Range<usize>>,
        call: Range<usize>,
    ) {
        let around = self.scopes.at(self.words.start(call.start));
        let end = call.end.min(self.words.count()).max(call.start + 1);
        let lines = self.words.line(call.start)..self.words.line(end - 1);
        let symbol = self
            .parts
            .operation(self.facts, Operation { lines, ..made });
        if let Some(code) = code.filter(|code| !code.is_empty()) {
            let body = self.words.start(code.start) as u32..self.words.tokens[code.end - 1].end;
            adopt(self.facts, symbol, body, around);
        }
    }
}

/// An operation whose handler and lines follow.
pub(super) fn plain<'a>(holder: &'a str, kind: &'a str, path: &'a str) -> Operation<'a> {
    Operation {
        kind,
        path,
        holder,
        handler: None,
        guards: Vec::new(),
        note: String::new(),
        lines: 0..0,
    }
}

/// `cancel-now` of `CancelNow`, `http-server` of `HTTPServer`.
#[cfg(any(feature = "lang-rust", feature = "lang-swift"))]
pub(super) fn kebab(name: &str) -> String {
    let letters: Vec<char> = name.chars().collect();
    let mut made = String::new();
    for (at, ch) in letters.iter().enumerate() {
        let before = at.checked_sub(1).map(|at| letters[at]);
        let starts = before.is_some_and(|before| {
            let small = letters.get(at + 1).is_some_and(|next| next.is_lowercase());
            !before.is_uppercase() || small
        });
        if ch.is_uppercase() && starts {
            made.push('-');
        }
        made.extend(ch.to_lowercase());
    }
    made
}
