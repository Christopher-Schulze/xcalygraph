//! Addresses that scripts register: Express, Koa and Hono (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::Tok;
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts, adopt};
use crate::domain::facts::Facts;
use crate::domain::hash::FastMap;
use std::ops::Range;

/// Methods of a router that register an address.
const VERBS: [(&str, &str); 9] = [
    ("get", "GET"),
    ("post", "POST"),
    ("put", "PUT"),
    ("patch", "PATCH"),
    ("delete", "DELETE"),
    ("del", "DELETE"),
    ("head", "HEAD"),
    ("options", "OPTIONS"),
    ("all", "ANY"),
];

/// What makes a router or an application.
#[derive(Clone, Copy, PartialEq)]
enum Made {
    /// `express()`, `new Koa()`: the start of every address.
    Root,
    /// `express.Router()`, `new Router()`: answers where it is mounted.
    Router,
    /// `new Hono()`: a root unless another one mounts it.
    Either,
}

pub(super) fn add<'t>(
    source: &'t str,
    lexed: &dyn Fn() -> &'t Paired<'t>,
    spans: &Spans,
    facts: &mut Facts,
) {
    let bytes = source.as_bytes();
    let states = |word: &str| memchr::memmem::find(bytes, word.as_bytes()).is_some();
    let (express, koa, hono) = (states("express"), states("koa"), states("hono"));
    if !express && !koa && !hono {
        return;
    }
    let mut reader = Reader {
        words: lexed(),
        scopes: Scopes::new(spans),
        routers: FastMap::default(),
        parts: Parts::default(),
        facts,
        made: 0,
        read: 0,
        express,
        koa,
        hono,
    };
    reader.find_routers();
    if reader.routers.is_empty() && !reader.makes_any() {
        return;
    }
    reader.read_calls();
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

struct Reader<'t, 'f> {
    words: &'f Paired<'t>,
    scopes: Scopes<'f>,
    /// Routers by the function around them and their name.
    routers: FastMap<(Option<u32>, &'t str), String>,
    parts: Parts,
    facts: &'f mut Facts,
    /// Routers without a name.
    made: usize,
    /// Tokens in front of it were read as part of a chain.
    read: usize,
    express: bool,
    koa: bool,
    hono: bool,
}

impl<'t> Reader<'t, '_> {
    fn scope(&self, at: usize) -> Option<u32> {
        self.scopes.at(self.words.start(at))
    }

    /// The router that a value makes, and the token behind its constructor.
    fn made(&self, at: usize) -> Option<(Made, usize)> {
        let words = &self.words;
        let new = words.at(at) == "new";
        let mut end = at + usize::from(new);
        if !words.is_word(end) {
            return None;
        }
        while words.at(end + 1) == "." && words.is_word(end + 2) {
            end += 2;
        }
        let path: String = (at + usize::from(new)..=end)
            .map(|at| words.at(at))
            .collect();
        // `new Hono<Env>()`
        let mut open = end + 1;
        if words.at(open) == "<" {
            open = (open..(open + 40).min(words.count())).find(|&at| words.at(at) == "(")?;
        }
        if words.at(open) != "(" {
            return None;
        }
        let made = match path.as_str() {
            "express" if self.express && !new => Made::Root,
            "express.Router" if self.express => Made::Router,
            "Router" if self.express && !new || self.koa && new => Made::Router,
            "KoaRouter" if self.koa && new => Made::Router,
            "Koa" if self.koa && new => Made::Root,
            "Hono" | "OpenAPIHono" if self.hono && new => Made::Either,
            _ => return None,
        };
        Some((made, words.behind(open)))
    }

    fn makes_any(&self) -> bool {
        (0..self.words.count()).any(|at| self.made(at).is_some())
    }

    /// `const router = Router()`, `let app: Express = express()`, `function routes(app: Express)`.
    fn find_routers(&mut self) {
        for at in 0..self.words.count() {
            if self.words.at(at) == "=" && self.words.at(at + 1) != "=" {
                let Some((made, _)) = self.made(at + 1) else {
                    continue;
                };
                let start = (at.saturating_sub(12)..at).rev().find(|&at| {
                    matches!(self.words.at(at), "const" | "let" | "var" | ";" | "{" | "}")
                });
                let name = match start {
                    Some(start) if matches!(self.words.at(start), "const" | "let" | "var") => {
                        start + 1
                    }
                    _ => at.saturating_sub(1),
                };
                if self.words.is_word(name) && self.words.before(name, 1) != "." {
                    self.declare(name, made, at + 1);
                }
                continue;
            }
            self.parameter(at);
        }
    }

    fn declare(&mut self, name: usize, made: Made, value: usize) {
        let scope = self.scope(name).filter(|&scope| {
            // The declaration itself is a symbol.
            self.facts.symbols[scope as usize].kind().is_callable()
        });
        let word = self.words.at(name);
        let holder = holder_name(scope, word);
        self.routers.insert((scope, word), holder.clone());
        self.state(&holder, made, value);
    }

    /// States what a constructor says about its router.
    fn state(&mut self, holder: &str, made: Made, value: usize) {
        match made {
            Made::Root => self.parts.root(holder),
            Made::Either => self.parts.either(holder),
            Made::Router => {}
        }
        // `new Router({ prefix: '/api' })`
        let Some((_, end)) = self.made(value) else {
            return;
        };
        let prefix = (value..end).find(|&at| {
            matches!(self.words.at(at), "prefix" | "basePath") && self.words.at(at + 1) == ":"
        });
        if let Some(prefix) = prefix.and_then(|at| self.text(at + 2)) {
            self.parts.own(holder, prefix);
        }
    }

    /// `app: Express`, `router: Router`: the router that a caller hands over.
    fn parameter(&mut self, at: usize) {
        let words = &self.words;
        let typed = words.is_word(at)
            && matches!(words.before(at, 1), "(" | ",")
            && words.at(at + 1) == ":"
            && self.express
            && {
                let mut end = at + 2;
                while words.at(end + 1) == "." {
                    end += 2;
                }
                matches!(
                    words.at(end),
                    "Express" | "Application" | "Router" | "IRouter"
                ) && matches!(words.at(end + 1), "," | ")")
            };
        if !typed {
            return;
        }
        let name = words.at(at);
        let scope = self
            .scope(at)
            .filter(|&scope| self.facts.symbols[scope as usize].kind().is_callable());
        if let Some(function) = scope {
            let holder = holder_name(scope, name);
            self.routers.insert((scope, name), holder.clone());
            self.parts.function(&holder, function);
        }
    }

    /// The router that a word means: of the function around it, else of the file.
    fn router(&self, at: usize) -> Option<String> {
        if !self.words.is_word(at) || self.words.before(at, 1) == "." {
            return None;
        }
        let name = self.words.at(at);
        let mut scope = self.scope(at);
        loop {
            if let Some(known) = self.routers.get(&(scope, name)) {
                return Some(known.clone());
            }
            scope = self.facts.symbols[scope? as usize].parent;
        }
    }

    fn read_calls(&mut self) {
        let mut at = 0;
        while at < self.words.count() {
            if at < self.read {
                at += 1;
                continue;
            }
            // `module.exports = router`, `export default Router().use(..)`
            let exports = self.words.at(at) == "default" && self.words.before(at, 1) == "export"
                || self.words.at(at) == "="
                    && self.words.before(at, 1) == "exports"
                    && self.words.before(at, 3) == "module";
            if exports {
                self.export(at + 1);
            } else if self.words.at(at) == "=" && self.made(at + 1).is_some() {
                // `const api = Router().use(..)`
                let start = (at.saturating_sub(12)..at)
                    .rev()
                    .find_map(|name| self.router(name));
                if let (Some(holder), Some((_, end))) = (start, self.made(at + 1)) {
                    self.chain(&holder, end);
                }
            } else if self.words.at(at + 1) == "."
                && let Some(holder) = self.router(at)
            {
                self.chain(&holder, at + 1);
            } else {
                self.handed(at);
            }
            at += 1;
        }
    }

    fn export(&mut self, value: usize) {
        if let Some(holder) = self.router(value) {
            self.parts.export(&holder, "default");
        } else if let Some((made, end)) = self.made(value) {
            let holder = self.nameless();
            self.state(&holder, made, value);
            self.chain(&holder, end);
            self.parts.export(&holder, "default");
        }
    }

    fn nameless(&mut self) -> String {
        self.made += 1;
        format!("#{}", self.made)
    }

    /// `routes(app)`: the function registers with the router that it gets.
    fn handed(&mut self, at: usize) {
        if !self.words.is_word(at) || self.words.at(at + 1) != "(" {
            return;
        }
        let first = self.words.arguments(at + 1).into_iter().next();
        let Some(first) = first.filter(|given| given.len() == 1) else {
            return;
        };
        if let Some(holder) = self.router(first.start) {
            let named = self.named(at);
            self.parts.mount_named(&holder, "", &named);
        }
    }

    /// The dotted name that ends or starts at a word.
    fn named(&self, at: usize) -> Named {
        let mut start = at;
        while self.words.before(start, 1) == "." && start >= 2 && self.words.is_word(start - 2) {
            start -= 2;
        }
        let mut end = at;
        while self.words.at(end + 1) == "." && self.words.is_word(end + 2) {
            end += 2;
        }
        Named {
            path: (start..=end).map(|at| self.words.at(at)).collect(),
            scope: self.scope(start),
            line: self.words.line(start),
        }
    }

    /// The text of a literal without substitutions.
    fn text(&self, at: usize) -> Option<&'t str> {
        let token = self.words.tokens.get(at)?;
        if !matches!(token.kind, Tok::Str | Tok::Rune | Tok::RawStr) {
            return None;
        }
        let text = self.words.at(at);
        let quote = text
            .chars()
            .next()
            .filter(|ch| matches!(ch, '"' | '\'' | '`'))?;
        text.strip_prefix(quote)?
            .strip_suffix(quote)
            .filter(|text| !text.contains("${"))
    }

    /// The calls on a router, one after the other: `.use(..).get(..)`; `at` is the first dot.
    fn chain(&mut self, holder: &str, at: usize) {
        let mut at = at;
        // `router.route('/x').get(..).post(..)`
        let mut stated: Option<&'t str> = None;
        while self.words.at(at) == "." && self.words.is_word(at + 1) {
            let method = self.words.at(at + 1);
            let mut open = at + 2;
            if self.words.at(open) == "<" {
                let near = (open..(open + 40).min(self.words.count()))
                    .find(|&at| self.words.at(at) == "(");
                let Some(found) = near else { return };
                open = found;
            }
            if self.words.at(open) != "(" {
                return;
            }
            let end = self.words.behind(open);
            let given = self.words.arguments(open);
            let verb = VERBS.iter().find(|(name, _)| *name == method);
            if let Some((_, verb)) = verb {
                self.verb(holder, verb, stated, &given, at + 1..end);
            } else {
                match method {
                    // Hono mounts with it, the others name an address.
                    "route" if given.len() == 1 => stated = self.text(given[0].start),
                    "route" => self.mount(holder, &given),
                    "use" => self.mount(holder, &given),
                    "prefix" | "basePath" => {
                        if let Some(prefix) = given.first().and_then(|it| self.text(it.start)) {
                            self.parts.own(holder, prefix);
                        }
                    }
                    _ => {}
                }
            }
            at = end;
        }
        self.read = self.read.max(at);
    }

    /// `router.get('/x', guard, handler)`.
    fn verb(
        &mut self,
        holder: &str,
        verb: &str,
        stated: Option<&'t str>,
        given: &[Range<usize>],
        call: Range<usize>,
    ) {
        let mut rest = given;
        let mut path = stated;
        if path.is_none() {
            let Some(first) = given.first() else { return };
            path = self.text(first.start).filter(|_| first.len() == 1);
            rest = &given[1..];
            // Koa: a name in front of the address.
            if self.koa
                && let Some(second) = rest.first()
                && let Some(other) = self.text(second.start).filter(|it| it.starts_with('/'))
            {
                path = Some(other);
                rest = &rest[1..];
            }
        }
        // `app.get('view engine')` reads a setting.
        let (Some(path), Some((last, guards))) = (path, rest.split_last()) else {
            return;
        };
        let guards: Vec<Named> = guards
            .iter()
            .flat_map(|it| self.guards(it.clone()))
            .collect();
        let handler = self.handler(last.clone());
        let around = self.scope(call.start);
        let lines = self.words.line(call.start)..self.words.line(call.end - 1);
        let symbol = self.parts.operation(
            self.facts,
            Operation {
                kind: verb,
                path,
                holder,
                handler,
                guards,
                note: String::new(),
                lines,
            },
        );
        if self.is_code(last.clone()) {
            let body = self.words.start(last.start) as u32..self.words.tokens[last.end - 1].end;
            adopt(self.facts, symbol, body, around);
        }
    }

    /// Whether an argument holds a function written in place.
    fn is_code(&self, given: Range<usize>) -> bool {
        given.clone().any(|at| {
            matches!(self.words.at(at), "function" | "=>")
                || self.words.at(at) == "=" && self.words.at(at + 1) == ">"
        })
    }

    /// The function that answers: `show`, `users.show`, `wrap(show)`.
    fn handler(&self, given: Range<usize>) -> Option<Named> {
        if self.is_code(given.clone()) || !self.words.is_word(given.start) {
            return None;
        }
        let mut end = given.start;
        while self.words.at(end + 1) == "." {
            end += 2;
        }
        if self.words.at(end + 1) == "(" && end + 1 < given.end {
            // `controller.show.bind(controller)`, `wrap(show)`
            if self.words.at(end) == "bind" && end >= given.start + 2 {
                let mut named = self.named(given.start);
                named.path = named.path.strip_suffix(".bind")?.to_owned();
                return Some(named);
            }
            let inner = self.words.arguments(end + 1);
            let single = inner.first().filter(|_| inner.len() == 1)?;
            return self
                .handler(single.clone())
                .or_else(|| Some(self.named(given.start)));
        }
        (end < given.end).then(|| self.named(given.start))
    }

    /// `auth`, `auth.required`, `limit(5)`, `[a, b]`.
    fn guards(&self, given: Range<usize>) -> Vec<Named> {
        if self.words.at(given.start) == "[" {
            let inner = self.words.arguments(given.start);
            return inner.into_iter().flat_map(|it| self.guards(it)).collect();
        }
        if self.is_code(given.clone()) || !self.words.is_word(given.start) {
            return Vec::new();
        }
        vec![self.named(given.start)]
    }

    /// `app.use('/api', guard, routes)`, `app.route('/api', routes)`, `app.use(router.routes())`.
    fn mount(&mut self, holder: &str, given: &[Range<usize>]) {
        let prefix = given
            .first()
            .filter(|it| it.len() == 1)
            .and_then(|it| self.text(it.start));
        let rest = if prefix.is_some() { &given[1..] } else { given };
        // A path that is no literal says nothing.
        if prefix.is_none()
            && given
                .first()
                .is_some_and(|it| self.words.at(it.start).starts_with(['\'', '"', '`', '/']))
        {
            return;
        }
        let below = prefix.filter(|prefix| !matches!(*prefix, "" | "/" | "*" | "/*"));
        let below = below.unwrap_or("").trim_end_matches("/*");
        // Guards beside a router stand in front of it alone, without one below the path.
        let router = |it: &Range<usize>| self.router(it.start);
        let above = match rest.iter().any(|it| router(it).is_some()) && rest.len() > 1 {
            true => {
                let inner = self.nameless();
                self.parts.mount(holder, below, &inner);
                inner
            }
            false => holder.to_owned(),
        };
        let below = if above == holder { below } else { "" };
        for it in rest {
            if self.words.at(it.start) == "[" {
                for guard in self.guards(it.clone()) {
                    self.parts.guard(&above, &guard, below);
                }
                continue;
            }
            if self.is_code(it.clone()) || !self.words.is_word(it.start) {
                continue;
            }
            if let Some(child) = self.router(it.start) {
                self.parts.mount(&above, below, &child);
                continue;
            }
            let mut named = self.named(it.start);
            // `users.routes()` of Koa, `new Users().router` is not followed.
            if let Some(router) = named.path.strip_suffix(".routes") {
                named.path = router.to_owned();
            }
            self.parts.guard(&above, &named, below);
            self.parts.mount_named(&above, below, &named);
        }
    }
}

/// Routers of a function are told apart from those of the file.
fn holder_name(scope: Option<u32>, name: &str) -> String {
    scope.map_or_else(|| name.to_owned(), |scope| format!("{scope}:{name}"))
}
