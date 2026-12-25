//! Addresses that scripts register: Express, Koa, Hono and Fastify (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::Tok;
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts, adopt};
use super::routes::CONSTANT;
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

/// What Fastify runs in front of a handler, in this order.
const HOOKS: [&str; 4] = ["onRequest", "preParsing", "preValidation", "preHandler"];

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
    file: &str,
    source: &'t str,
    lexed: &dyn Fn() -> &'t Paired<'t>,
    spans: &Spans,
    facts: &mut Facts,
) {
    let bytes = source.as_bytes();
    let states = |word: &str| memchr::memmem::find(bytes, word.as_bytes()).is_some();
    let (express, koa, hono) = (states("express"), states("koa"), states("hono"));
    let fastify = states("fastify");
    if !express && !koa && !hono && !fastify {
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
        fastify,
        file,
    };
    reader.find_routers();
    reader.find_plugins();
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
    fastify: bool,
    file: &'f str,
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
        let mut path = String::new();
        // `require('express')()`, `require('express').Router()`
        if words.at(end) == "require" && words.at(end + 1) == "(" {
            path.push_str(self.text(end + 2)?);
            end = words.behind(end + 1);
            if words.at(end) == "." {
                path.push('.');
                end += 1;
            }
        }
        if words.is_word(end) {
            let start = end;
            while words.at(end + 1) == "." && words.is_word(end + 2) {
                end += 2;
            }
            path.extend((start..=end).map(|at| words.at(at)));
            end += 1;
        }
        // `new Hono<Env>()`
        let mut open = end;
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
            "fastify" | "Fastify" if self.fastify && !new => Made::Root,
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
                } else if let Some(field) = self.field_name(name.saturating_sub(2)) {
                    let holder = field.to_owned();
                    self.routers.insert((None, field), holder.clone());
                    self.state(&holder, made, at + 1);
                }
                continue;
            }
            self.parameter(at);
        }
    }

    /// `this.router` as the source writes it.
    fn field_name(&self, at: usize) -> Option<&'t str> {
        let words = self.words;
        let field = words.at(at) == "this" && words.at(at + 1) == "." && words.is_word(at + 2);
        let end = words.tokens.get(at + 2)?.end as usize;
        field.then(|| &words.text[words.start(at)..end])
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
            && (self.express || self.fastify)
            && {
                let mut end = at + 2;
                while words.at(end + 1) == "." {
                    end += 2;
                }
                matches!(
                    words.at(end),
                    "Express" | "Application" | "Router" | "IRouter" | "FastifyInstance"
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
                    let made = self.chain(&holder, end);
                    let name = at.saturating_sub(1);
                    if made != holder && self.words.is_word(name) {
                        let scope = self.callable(name);
                        self.routers.insert((scope, self.words.at(name)), made);
                    }
                }
            } else if self.words.at(at + 1) == "."
                && let Some(holder) = self.router(at)
            {
                let made = self.chain(&holder, at + 1);
                // `const api = app.basePath('/api')`
                if made != holder && self.words.before(at, 1) == "=" {
                    let name = at.saturating_sub(2);
                    let scope = self.callable(name);
                    self.routers.insert((scope, self.words.at(name)), made);
                }
            } else if let Some(field) = self.field_name(at)
                && let Some(holder) = self.routers.get(&(None, field)).cloned()
            {
                self.chain(&holder, at + 3);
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

    /// `require('./users')`: the router that a module exports.
    fn required(&self, at: usize) -> Option<Named> {
        let words = self.words;
        let module =
            (words.at(at) == "require" && words.at(at + 1) == "(").then(|| self.text(at + 2))??;
        let line = words.line(at);
        module.starts_with('.').then(|| Named {
            path: format!("require:{module}"),
            scope: None,
            line,
        })
    }

    /// An address: a text, `API.users` and what a template fills in, which the resolver reads.
    fn address(&self, given: &Range<usize>) -> Option<String> {
        let words = self.words;
        if given.len() == 1
            && let Some(text) = self.text(given.start)
        {
            return Some(text.to_owned());
        }
        if given.is_empty() || self.is_code(given.clone()) {
            return None;
        }
        let end = words.tokens.get(given.end - 1)?.end as usize;
        let written = &words.text[words.start(given.start)..end];
        let name = |text: &str| {
            text.chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '.'))
        };
        let Some(template) = written
            .strip_prefix('`')
            .and_then(|it| it.strip_suffix('`'))
        else {
            return name(written).then(|| format!("{CONSTANT}{written}{CONSTANT}"));
        };
        let mut made = String::new();
        let mut rest = template;
        while let Some((before, behind)) = rest.split_once("${") {
            made.push_str(before);
            let (inner, behind) = behind.split_once('}')?;
            match name(inner) {
                true => made.push_str(&format!("{CONSTANT}{inner}{CONSTANT}")),
                false => made.push_str(&format!("{{{inner}}}")),
            }
            rest = behind;
        }
        made.push_str(rest);
        Some(made)
    }

    /// Whether a name is a constant of the file or written like one: `API_PREFIX`, `PATHS.users`.
    fn is_constant(&self, given: &Range<usize>) -> bool {
        let first = self.words.at(given.start);
        let shouts = first.len() > 1
            && first.contains(|ch: char| ch.is_ascii_uppercase())
            && !first.contains(|ch: char| ch.is_lowercase());
        let states = || {
            self.facts.symbols.iter().any(|symbol| {
                let value = symbol
                    .signature
                    .split_once('=')
                    .map_or("", |(_, value)| value);
                *symbol.name == *first && value.trim_start().starts_with(['\'', '"', '`'])
            })
        };
        self.words.is_word(given.start)
            && self.words.at(given.end - 1) != ")"
            && (shouts || given.len() == 1 && states())
    }

    /// One address or a list of them.
    fn addresses(&self, given: &Range<usize>) -> Vec<String> {
        if self.words.at(given.start) == "[" {
            let list = self.words.arguments(given.start);
            return list.iter().filter_map(|it| self.address(it)).collect();
        }
        self.address(given).into_iter().collect()
    }

    /// `routes(app)`: the function registers with the router that it gets.
    fn handed(&mut self, at: usize) {
        if !self.words.is_word(at) || self.words.at(at + 1) != "(" {
            return;
        }
        // `require('./routes')(app)`
        let module = self.required(at);
        let open = match module {
            Some(_) => self.words.behind(at + 1),
            None => at + 1,
        };
        let first = self.words.arguments(open).into_iter().next();
        let Some(first) = first.filter(|given| given.len() == 1) else {
            return;
        };
        if let (Some(module), Some(holder)) = (&module, self.router(first.start)) {
            self.parts.mount_named(&holder, "", module);
            return;
        }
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
    /// Returns the router that they end with.
    fn chain(&mut self, holder: &str, at: usize) -> String {
        let mut holder = holder.to_owned();
        let mut at = at;
        // `router.route('/x').get(..).post(..)`
        let mut stated: Option<String> = None;
        while self.words.at(at) == "." && self.words.is_word(at + 1) {
            let method = self.words.at(at + 1);
            let mut open = at + 2;
            if self.words.at(open) == "<" {
                let near = (open..(open + 40).min(self.words.count()))
                    .find(|&at| self.words.at(at) == "(");
                let Some(found) = near else { return holder };
                open = found;
            }
            if self.words.at(open) != "(" {
                return holder;
            }
            let end = self.words.behind(open);
            let given = self.words.arguments(open);
            let verb = VERBS.iter().find(|(name, _)| *name == method);
            if let Some((_, verb)) = verb {
                self.verb(&holder, verb, stated.as_deref(), &given, at + 1..end);
                // Hono: `.get('/x', show).post(create)`
                if self.hono
                    && let Some(first) = given.first()
                {
                    let path = self.text(first.start).filter(|_| first.len() == 1);
                    stated = path.map(str::to_owned).or(stated);
                }
            } else {
                match method {
                    "register" if self.fastify => self.plugin(&holder, &given),
                    "addHook" if self.fastify => self.hook(&holder, &given),
                    "route"
                        if self.fastify
                            && given.len() == 1
                            && self.words.at(given[0].start) == "{" =>
                    {
                        self.stated(&holder, given[0].start, at + 1..end);
                    }
                    // Hono mounts with it, the others name an address.
                    "route" if given.len() == 1 => stated = self.address(&given[0]),
                    // `app.on('GET', '/x', show)`
                    "on" if self.hono && given.len() > 2 => {
                        for at in given[0].clone() {
                            if let Some(verb) = self.text(at) {
                                let verb = verb.to_ascii_uppercase();
                                self.verb(&holder, &verb, None, &given[1..], at + 1..end);
                            }
                        }
                    }
                    "basePath" if self.hono => {
                        if let Some(prefix) = given.first().and_then(|it| self.address(it)) {
                            let inner = self.nameless();
                            self.parts.mount(&holder, &prefix, &inner);
                            holder = inner;
                        }
                    }
                    "route" => self.mount(&holder, &given),
                    "use" => self.mount(&holder, &given),
                    "prefix" => {
                        if let Some(prefix) = given.first().and_then(|it| self.text(it.start)) {
                            self.parts.own(&holder, prefix);
                        }
                    }
                    _ => {}
                }
            }
            at = end;
        }
        self.read = self.read.max(at);
        holder
    }

    /// `router.get('/x', guard, handler)`.
    fn verb(
        &mut self,
        holder: &str,
        verb: &str,
        stated: Option<&str>,
        given: &[Range<usize>],
        call: Range<usize>,
    ) {
        let mut rest = given;
        let mut paths: Vec<String> = stated.into_iter().map(str::to_owned).collect();
        let first = given
            .first()
            .map(|it| self.words.at(it.start))
            .unwrap_or("");
        let own = first.starts_with(['\'', '"', '`', '[']);
        if paths.is_empty() || self.hono && own {
            let Some(first) = given.first() else { return };
            paths = self.addresses(first);
            rest = &given[1..];
            // Koa: a name in front of the address.
            if self.koa
                && let Some(second) = rest.first()
                && let Some(other) = self.text(second.start).filter(|it| it.starts_with('/'))
            {
                paths = vec![other.to_owned()];
                rest = &rest[1..];
            }
        }
        // `app.get('view engine')` reads a setting.
        let Some((last, guards)) = rest.split_last() else {
            return;
        };
        let mut guards: Vec<Named> = guards
            .iter()
            .flat_map(|it| match self.words.at(it.start) {
                "{" if self.fastify => self.stated_guards(it.start),
                _ => self.guards(it.clone()),
            })
            .collect();
        // Fastify: `app.get('/x', { preHandler: auth, handler: show })`
        let mut last = last.clone();
        if self.fastify
            && self.words.at(last.start) == "{"
            && let Some(handler) = self.field(last.start, "handler")
        {
            guards.extend(self.stated_guards(last.start));
            last = handler;
        }
        for path in paths {
            self.answer(holder, verb, &path, guards.clone(), &last, call.clone());
        }
    }

    fn answer(
        &mut self,
        holder: &str,
        verb: &str,
        path: &str,
        guards: Vec<Named>,
        last: &Range<usize>,
        call: Range<usize>,
    ) {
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

    /// The value of a field of the object at `open`: `preHandler: audit`, `handler`.
    fn field(&self, open: usize, name: &str) -> Option<Range<usize>> {
        let fields = self.words.arguments(open);
        let field = fields
            .into_iter()
            .find(|it| self.words.at(it.start) == name)?;
        match self.words.at(field.start + 1) {
            ":" => Some(field.start + 2..field.end),
            // `handler,` and `async handler(request) { .. }`
            _ => Some(field),
        }
    }

    /// Hooks of one address, in the order in which Fastify runs them.
    fn stated_guards(&self, open: usize) -> Vec<Named> {
        let fields = HOOKS.iter().filter_map(|name| self.field(open, name));
        fields.flat_map(|value| self.guards(value)).collect()
    }

    /// `fastify.route({ method: 'POST', url: '/ban', preHandler: audit, handler: ban })`.
    fn stated(&mut self, holder: &str, open: usize, call: Range<usize>) {
        let url = self.field(open, "url").or_else(|| self.field(open, "path"));
        let (Some(url), Some(method), Some(handler)) = (
            url.and_then(|it| self.text(it.start)),
            self.field(open, "method"),
            self.field(open, "handler"),
        ) else {
            return;
        };
        let guards = self.stated_guards(open);
        for verb in method.filter_map(|at| self.text(at)).collect::<Vec<_>>() {
            let verb = verb.to_ascii_uppercase();
            self.answer(holder, &verb, url, guards.clone(), &handler, call.clone());
        }
    }

    /// `fastify.addHook('onRequest', auth)`: it runs for everything of its plugin.
    fn hook(&mut self, holder: &str, given: &[Range<usize>]) {
        let [name, hook] = given else { return };
        let Some(name) = self.text(name.start).filter(|name| HOOKS.contains(name)) else {
            return;
        };
        if self.is_code(hook.clone()) {
            let line = self.words.line(hook.start);
            let guard = Named {
                path: format!("'{name} {}:{line}", self.file),
                scope: None,
                line,
            };
            self.parts.guard_all(holder, &guard);
        }
        for guard in self.guards(hook.clone()) {
            self.parts.guard_all(holder, &guard);
        }
    }

    /// `fastify.register(admin, { prefix: '/admin' })`.
    fn plugin(&mut self, holder: &str, given: &[Range<usize>]) {
        let Some(plugin) = given.first() else { return };
        let options = given.get(1).filter(|it| self.words.at(it.start) == "{");
        let prefix = options.and_then(|it| self.field(it.start, "prefix"));
        let prefix = match prefix {
            Some(prefix) => match self.address(&prefix) {
                Some(text) => text,
                None => return,
            },
            None => String::new(),
        };
        let prefix = prefix.as_str();
        // `register(async (child) => { child.get(..) }, { prefix: '/x' })`
        if self.is_code(plugin.clone()) {
            if let Some(inner) = self.first_parameter(plugin.start) {
                self.parts.mount(holder, prefix, &inner);
            }
            return;
        }
        // `register(autoload, { dir: path.join(__dirname, 'routes') })`
        if let Some(folder) = options.and_then(|it| self.field(it.start, "dir")) {
            let texts: Vec<&str> = folder.filter_map(|at| self.text(at)).collect();
            let flat = options.and_then(|it| self.field(it.start, "dirNameRoutePrefix"));
            let flat = flat.is_some_and(|it| self.words.at(it.start) == "false");
            let cascades = options.and_then(|it| self.field(it.start, "cascadeHooks"));
            let cascades = cascades.is_some_and(|it| self.words.at(it.start) == "true");
            if !texts.is_empty() && !flat {
                self.parts
                    .folder(holder, prefix, &texts.join("/"), cascades);
            }
            return;
        }
        if self.words.is_word(plugin.start) {
            // `fp(app)`
            let mut named = self.named(plugin.start);
            if self.words.at(plugin.start + 1) == "("
                && let Some(inner) = self.words.arguments(plugin.start + 1).first()
                && self.words.is_word(inner.start)
            {
                named = self.named(inner.start);
            }
            self.parts.mount_named(holder, prefix, &named);
        }
    }

    /// The holder that the first parameter of a function written in place means.
    fn first_parameter(&mut self, at: usize) -> Option<String> {
        let words = &self.words;
        let mut start = at;
        while matches!(words.at(start), "async" | "function") {
            start += 1;
        }
        if words.at(start) != "(" && words.is_word(start) && words.at(start + 1) == "(" {
            start += 1;
        }
        start += usize::from(words.at(start) == "(");
        if !words.is_word(start) {
            return None;
        }
        let (scope, name) = (self.callable(start), words.at(start));
        let known = self.routers.get(&(scope, name)).cloned();
        Some(known.unwrap_or_else(|| {
            let holder = holder_name(scope, name);
            self.routers.insert((scope, name), holder.clone());
            holder
        }))
    }

    /// A plugin that registers others is what `fastify start` runs, unless something registers it.
    fn starts(&mut self, holder: &str) {
        let registers = (0..self.words.count())
            .any(|at| self.words.at(at) == "register" && self.words.before(at, 1) == ".");
        if registers {
            self.parts.either(holder);
        }
    }

    fn callable(&self, at: usize) -> Option<u32> {
        let mut scope = self.scope(at);
        while let Some(symbol) = scope {
            let own = &self.facts.symbols[symbol as usize];
            if own.kind().is_callable() {
                break;
            }
            scope = own.parent;
        }
        scope
    }

    /// The function that a module exports is a plugin: `module.exports = async function (fastify)`,
    /// `const plugin: FastifyPluginAsync = async (fastify) => ..; export default fp(plugin)`.
    fn find_plugins(&mut self) {
        // A module that names its own prefix answers there; that is not followed.
        if !self.fastify && !self.express
            || (0..self.words.count()).any(|at| self.words.at(at) == "autoPrefix")
        {
            return;
        }
        for at in 0..self.words.count() {
            // `fastify.register(orders, ..)` with a function of the file
            if self.fastify
                && self.words.at(at) == "register"
                && self.words.before(at, 1) == "."
                && self.words.is_word(at + 2)
                && let Some(start) = self.declaration(self.words.at(at + 2))
                && let Some(holder) = self.first_parameter(start)
                && let Some(function) = self.callable(start + 1)
            {
                self.parts.function(&holder, function);
            }
            let exports = self.words.at(at) == "default" && self.words.before(at, 1) == "export"
                || self.words.at(at) == "=" && self.words.before(at, 1) == "exports";
            // `const plugin: FastifyPluginAsyncTypebox = async (fastify) => ..`
            let typed = self.words.at(at) == "="
                && self.words.before(at, 1).starts_with("FastifyPlugin")
                && self.words.before(at, 2) == ":";
            if !exports && !typed {
                continue;
            }
            let mut value = at + 1;
            if matches!(self.words.at(value), "fp" | "fastifyPlugin" | "plugin")
                && self.words.at(value + 1) == "("
            {
                value += 2;
            }
            let mut end = value;
            while matches!(self.words.at(end), "async" | "function") {
                end += 1;
            }
            let code = end > value || self.words.at(value) == "(";
            if code {
                if let Some(holder) = self.first_parameter(value) {
                    self.starts(&holder);
                    if let Some(function) = self.callable(end + 2).filter(|_| typed) {
                        self.parts.function(&holder, function);
                    }
                    self.parts.export(&holder, "default");
                }
            } else if self.words.is_word(value) {
                // A function of this file that is declared above or below.
                let start = self.declaration(self.words.at(value));
                if let Some(holder) = start.and_then(|at| self.first_parameter(at)) {
                    self.starts(&holder);
                    self.parts.export(&holder, "default");
                }
            }
        }
    }

    /// Where the parameters of a function of the file start, or the function that a name holds.
    fn declaration(&self, name: &str) -> Option<usize> {
        let words = self.words;
        let at = (0..words.count()).find(|&at| {
            words.at(at) == name
                && matches!(words.before(at, 1), "function" | "const" | "let" | "var")
        })?;
        let start = match words.at(at + 1) {
            "(" => at + 1,
            _ => (at..(at + 12).min(words.count()))
                .find(|&at| words.at(at) == "=" && words.at(at + 1) != ">")
                .map_or(at, |at| at + 1),
        };
        matches!(words.at(start), "(" | "async").then_some(start)
    }

    /// Whether an argument holds a function written in place.
    fn is_code(&self, given: Range<usize>) -> bool {
        given.clone().any(|at| {
            matches!(self.words.at(at), "function" | "=>")
                || self.words.at(at) == "=" && self.words.at(at + 1) == ">"
        })
    }

    /// Whether an argument passes a function: one of the file, one that an import names, a member.
    fn is_function(&self, given: &Range<usize>) -> bool {
        let words = self.words;
        if self.is_code(given.clone()) || words.at(given.end - 1) == ")" {
            return true;
        }
        let name = words.at(given.start);
        let declared = |symbol: &crate::domain::facts::Symbol| {
            *symbol.name == *name && symbol.kind().is_callable()
        };
        words.is_word(given.start)
            && (given.len() > 1
                || self.facts.symbols.iter().any(declared)
                || self
                    .facts
                    .imports
                    .iter()
                    .any(|import| import.names.iter().any(|known| **known == *name)))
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
            // `controller(db)` makes a function, `wrap(show)` gets one.
            let inner = self.words.arguments(end + 1);
            let single = inner
                .first()
                .filter(|it| inner.len() == 1 && self.is_function(it));
            let Some(single) = single else {
                return Some(self.named(given.start));
            };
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
        let Some(first) = given.first() else { return };
        let quoted = self.words.at(first.start).starts_with(['\'', '"', '`']);
        let listed = self.words.at(first.start) == "["
            && self.words.at(first.start + 1).starts_with(['\'', '"', '`']);
        if listed {
            for path in self.addresses(first) {
                self.mount_below(holder, Some(&path), given);
            }
            return;
        }
        let stated = quoted || given.len() > 1 && self.is_constant(first);
        let prefix = stated.then(|| self.address(first)).flatten();
        self.mount_below(holder, prefix.as_deref(), given);
    }

    fn mount_below(&mut self, holder: &str, prefix: Option<&str>, given: &[Range<usize>]) {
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
            if let Some(module) = self.required(it.start) {
                self.parts.mount_named(&above, below, &module);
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
