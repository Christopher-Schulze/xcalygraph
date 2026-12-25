//! What Rust programs register: addresses with axum, actix-web and Rocket, commands with clap
//! (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok};
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts, adopt};
use super::route_reader::kebab;
use crate::domain::facts::{Facts, SymKind};
use crate::domain::hash::FastMap;
use std::ops::Range;

const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let web = ["axum", "actix_web", "rocket", "Router"]
        .iter()
        .any(|word| states(word));
    let clap = states("Subcommand") || states("clap");
    // Attributes stand in files that name no framework: `#[macro_use] extern crate rocket`.
    let marks = VERBS.iter().any(|verb| states(&format!("#[{verb}(\""))) || states("#[catch(");
    if !web && !clap && !marks {
        return;
    }
    let mut reader = Reader {
        words: Paired::new(source, Lexer::new_rs(source.as_bytes())),
        scopes: Scopes::new(spans),
        routers: FastMap::default(),
        parts: Parts::default(),
        facts,
        made: 0,
    };
    reader.read();
    if clap {
        reader.commands();
    }
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

struct Reader<'t, 'f> {
    words: Paired<'t>,
    scopes: Scopes<'f>,
    routers: FastMap<(Option<u32>, &'t str), String>,
    parts: Parts,
    facts: &'f mut Facts,
    made: usize,
}

impl<'t> Reader<'t, '_> {
    fn function(&self, at: usize) -> Option<u32> {
        let mut scope = self.scopes.at(self.words.start(at));
        while let Some(symbol) = scope {
            let around = &self.facts.symbols[symbol as usize];
            if matches!(around.kind(), SymKind::Fn | SymKind::Method) {
                return scope;
            }
            scope = around.parent;
        }
        None
    }

    fn nameless(&mut self) -> String {
        self.made += 1;
        format!("#{}", self.made)
    }

    fn text(&self, given: &Range<usize>) -> Option<&'t str> {
        let token = self
            .words
            .tokens
            .get(given.start)
            .filter(|_| given.len() == 1)?;
        matches!(token.kind, Tok::Str | Tok::RawStr)
            .then(|| self.words.at(given.start).trim_matches('"'))
    }

    /// `orders::show` from its first word, and the token behind it.
    fn path(&self, at: usize) -> (String, usize) {
        let words = &self.words;
        let mut end = at;
        loop {
            let mut next = end + 1;
            if words.at(next) != ":" || words.at(next + 1) != ":" {
                break;
            }
            next += 2;
            // `Router::<State>::new`
            if words.at(next) == "<" {
                let mut depth = 0_usize;
                while next < words.count() {
                    match words.at(next) {
                        "<" => depth += 1,
                        ">" => depth -= 1,
                        _ => {}
                    }
                    next += 1;
                    if depth == 0 {
                        break;
                    }
                }
                if words.at(next) != ":" || words.at(next + 1) != ":" {
                    break;
                }
                next += 2;
            }
            if !words.is_word(next) {
                break;
            }
            end = next;
        }
        let mut path = String::new();
        let mut depth = 0_usize;
        for at in at..=end {
            match words.at(at) {
                "<" => depth += 1,
                ">" => depth -= 1,
                _ if depth > 0 => {}
                word => path.push_str(word),
            }
        }
        (path.replace("::::", "::"), end + 1)
    }

    fn named(&self, at: usize) -> Named {
        Named {
            path: self.path(at).0,
            scope: self.scopes.at(self.words.start(at)),
            line: self.words.line(at),
        }
    }

    fn router(&self, at: usize) -> Option<String> {
        let name = self.words.at(at);
        [self.function(at), None]
            .into_iter()
            .find_map(|scope| self.routers.get(&(scope, name)).cloned())
    }

    fn read(&mut self) {
        let mut at = 0;
        while at < self.words.count() {
            if self.words.at(at) == "#" && self.words.at(at + 1) == "[" {
                self.attribute(at + 2);
                at += 1;
                continue;
            }
            if !self.words.is_word(at) || matches!(self.words.before(at, 1), "." | ":") {
                at += 1;
                continue;
            }
            self.parameter(at);
            let Some((holder, end, root)) = self.expression(at) else {
                at += 1;
                continue;
            };
            self.placed(at, end, &holder, root);
            at = end.max(at + 1);
        }
    }

    /// What a router expression is: a variable, the result of a function, an application.
    fn placed(&mut self, at: usize, end: usize, holder: &str, root: bool) {
        let words = &self.words;
        let function = self.function(at);
        if root {
            self.parts.root(holder);
        } else {
            self.parts.either(holder);
        }
        // `let mut app: Router = ..`
        let start = (at.saturating_sub(14)..at)
            .rev()
            .find(|&at| matches!(words.at(at), "let" | ";" | "{" | "}"));
        if words.before(at, 1) == "="
            && let Some(start) = start
        {
            let name = match words.at(start) {
                "let" => start + 1 + usize::from(words.at(start + 1) == "mut"),
                // `app = app.merge(..)`
                _ => at - 2,
            };
            if words.is_word(name) {
                self.routers
                    .insert((function, words.at(name)), holder.to_owned());
            }
            return;
        }
        // The last expression of a function, `return ..`, `Ok(router)`
        let last = matches!(words.at(end), "}" | ")") || words.before(at, 1) == "return";
        if let Some(function) = function.filter(|_| last && !root) {
            let signature = &self.facts.symbols[function as usize].signature;
            if signature.contains("Router") || signature.contains("Scope") {
                self.parts.function(holder, function);
            }
        }
    }

    /// `cfg: &mut web::ServiceConfig`.
    fn parameter(&mut self, at: usize) {
        if self.words.at(at) != "ServiceConfig"
            && self.path(at).0.rsplit("::").next() != Some("ServiceConfig")
        {
            return;
        }
        let name = (at.saturating_sub(4)..at)
            .rev()
            .find(|&at| self.words.at(at) == ":" && self.words.before(at, 1) != ":")
            .map(|at| at - 1);
        if let (Some(name), Some(function)) = (name, self.function(at)) {
            let word = self.words.at(name);
            let holder = format!("{function}:{word}");
            self.routers.insert((Some(function), word), holder.clone());
            self.parts.function(&holder, function);
        }
    }

    /// A router with the calls on it: its name, the token behind it, whether it is an application.
    fn expression(&mut self, at: usize) -> Option<(String, usize, bool)> {
        let (path, open) = self.path(at);
        if self.words.at(open) != "(" {
            // `app.nest(..)`
            let holder = self.router(at).filter(|_| open == at + 1)?;
            if self.words.at(open) != "." {
                return Some((holder, open, false));
            }
            let (made, end) = self.chain(holder, open);
            return Some((made, end, false));
        }
        let end = self.words.behind(open);
        let given = self.words.arguments(open);
        let last = path.rsplit("::").next().unwrap_or(&path);
        let before = path.strip_suffix(last).unwrap_or("").trim_end_matches(':');
        let of = before.rsplit("::").next().unwrap_or("");
        let (root, prefix) = match (of, last) {
            ("Router", "new") => (false, None),
            ("App", "new") => (true, None),
            ("rocket", "build" | "ignite" | "custom") => (true, None),
            ("web", "scope" | "resource") => (false, given.first().and_then(|it| self.text(it))),
            _ => return None,
        };
        let holder = self.nameless();
        if let Some(prefix) = prefix {
            self.parts.own(&holder, prefix);
        }
        let (made, end) = self.chain(holder, end);
        Some((made, end, root))
    }

    /// `.route("/x", get(h)).nest("/y", r)`; returns the router at the end and the token behind.
    fn chain(&mut self, holder: String, at: usize) -> (String, usize) {
        let mut holder = holder;
        let mut at = at;
        while self.words.at(at) == "." && self.words.is_word(at + 1) && self.words.at(at + 2) == "("
        {
            let method = self.words.at(at + 1);
            let open = at + 2;
            let end = self.words.behind(open);
            let given = self.words.arguments(open);
            let first = given.first().and_then(|it| self.text(it));
            match (method, given.as_slice()) {
                ("route", [_, handler]) => {
                    if let Some(path) = first {
                        self.handlers(&holder, path, handler.clone(), at + 1..end);
                    }
                }
                // `web::resource("/x").route(web::get().to(show))`
                ("route" | "to", [handler]) => {
                    self.handlers(&holder, "", handler.clone(), at + 1..end)
                }
                ("nest" | "nest_service", [_, child]) => {
                    if let Some(prefix) = first {
                        self.mount(&holder, prefix, child.clone());
                    }
                }
                ("merge" | "service", [child]) => self.mount(&holder, "", child.clone()),
                ("configure", [function]) => self.mount(&holder, "", function.clone()),
                ("mount" | "register", [_, list]) => {
                    if let Some(prefix) = first {
                        let inside = (list.start..list.end)
                            .find(|&at| matches!(self.words.at(at), "[" | "("));
                        for given in inside.map_or(Vec::new(), |open| self.words.arguments(open)) {
                            if self.words.is_word(given.start) {
                                let named = self.named(given.start);
                                self.parts.mount_named(&holder, prefix, &named);
                            }
                        }
                    }
                }
                ("layer" | "route_layer", [layer]) => {
                    // It runs before the routes that stand in front of it.
                    if let Some(guard) = self.layer(layer.clone()) {
                        let (inner, outer) = (self.nameless(), self.nameless());
                        self.parts.mount(&inner, "", &holder);
                        self.parts.guard_all(&inner, &guard);
                        self.parts.mount(&outer, "", &inner);
                        holder = outer;
                    }
                }
                ("wrap", [layer]) => {
                    if let Some(guard) = self.layer(layer.clone()) {
                        self.parts.guard_all(&holder, &guard);
                    }
                }
                _ => {}
            }
            at = end;
        }
        // `.await?`
        (holder, at)
    }

    /// `from_fn(auth)`, `middleware::from_fn_with_state(state, auth)`, `CorsLayer::new()`.
    fn layer(&self, given: Range<usize>) -> Option<Named> {
        if !self.words.is_word(given.start) {
            return None;
        }
        let (path, open) = self.path(given.start);
        let last = path.rsplit("::").next().unwrap_or(&path);
        if last.starts_with("from_fn") && self.words.at(open) == "(" {
            let inner = self.words.arguments(open);
            return inner
                .last()
                .filter(|it| self.words.is_word(it.start))
                .map(|it| self.named(it.start));
        }
        // A layer of a package by the name of its type.
        let holder = path
            .strip_suffix("::new")
            .or_else(|| path.strip_suffix("::default"))
            .unwrap_or(&path);
        Some(Named {
            path: format!("'{holder}"),
            ..self.named(given.start)
        })
    }

    /// Hangs a router, a registered function or what a function returns below a prefix.
    fn mount(&mut self, holder: &str, prefix: &str, child: Range<usize>) {
        if !self.words.is_word(child.start) {
            return;
        }
        if let Some((inner, ..)) = self.expression(child.start) {
            self.parts.mount(holder, prefix, &inner);
            return;
        }
        // `orders::router().layer(..)`
        let (_, open) = self.path(child.start);
        let named = self.named(child.start);
        if self.words.at(open) == "(" && self.words.at(self.words.behind(open)) == "." {
            let inner = self.nameless();
            self.parts.mount_named(&inner, "", &named);
            let (made, _) = self.chain(inner, self.words.behind(open));
            self.parts.mount(holder, prefix, &made);
            return;
        }
        self.parts.mount_named(holder, prefix, &named);
    }

    /// `get(show).delete(remove)`, `web::post().to(create)`, `any(handle)`.
    fn handlers(&mut self, holder: &str, path: &str, given: Range<usize>, call: Range<usize>) {
        if !self.words.is_word(given.start) {
            return;
        }
        let (first, mut open) = self.path(given.start);
        let mut verb = first.rsplit("::").next().unwrap_or(&first).to_owned();
        let mut guards: Vec<Named> = Vec::new();
        let mut found: Vec<(String, Range<usize>)> = Vec::new();
        while self.words.at(open) == "(" && open < given.end {
            let inner = self.words.arguments(open);
            let end = self.words.behind(open);
            let kind = verb.trim_end_matches("_service");
            if VERBS.contains(&kind) || matches!(kind, "any" | "route") {
                let upper = if VERBS.contains(&kind) {
                    kind.to_ascii_uppercase()
                } else {
                    "ANY".to_owned()
                };
                match inner.first() {
                    Some(handler) => found.push((upper, handler.clone())),
                    // `web::get().to(show)`
                    None => {
                        // `web::route().guard(guard::Post()).to(create)`
                        let guard = (end..given.end).find_map(|at| {
                            let verb = self.words.at(at).to_ascii_lowercase();
                            (VERBS.contains(&verb.as_str())
                                && self.words.before(at, 1) == ":"
                                && self.words.before(at, 3) == "guard")
                                .then(|| verb.to_ascii_uppercase())
                        });
                        let upper = guard.filter(|_| kind == "route").unwrap_or(upper);
                        let mut next = end;
                        while self.words.at(next) == "." && self.words.at(next + 2) == "(" {
                            if matches!(self.words.at(next + 1), "to" | "to_async") {
                                let handler = self.words.arguments(next + 2).into_iter().next();
                                found.extend(handler.map(|handler| (upper.clone(), handler)));
                            }
                            next = self.words.behind(next + 2);
                        }
                    }
                }
            } else if matches!(kind, "layer" | "route_layer")
                && let Some(layer) = inner.first()
            {
                guards.extend(self.layer(layer.clone()));
            }
            if self.words.at(end) != "." || !self.words.is_word(end + 1) {
                break;
            }
            verb = self.words.at(end + 1).to_owned();
            open = end + 2;
        }
        for (verb, handler) in found {
            let code = matches!(self.words.at(handler.start), "|" | "move" | "async" | "||");
            let named =
                (!code && self.words.is_word(handler.start)).then(|| self.named(handler.start));
            let around = self.scopes.at(self.words.start(call.start));
            let lines = self.words.line(call.start)..self.words.line(call.end - 1);
            let symbol = self.parts.operation(
                self.facts,
                Operation {
                    kind: &verb,
                    path,
                    holder,
                    handler: named,
                    guards: guards.clone(),
                    note: String::new(),
                    lines,
                },
            );
            if code {
                let body =
                    self.words.start(handler.start) as u32..self.words.tokens[handler.end - 1].end;
                adopt(self.facts, symbol, body, around);
            }
        }
    }

    /// `#[get("/orders/<id>")]` of actix-web and Rocket: the function answers where it is mounted.
    fn attribute(&mut self, at: usize) {
        let (path, open) = self.path(at);
        let last = path.rsplit("::").next().unwrap_or(&path);
        let catch = last == "catch";
        if !(VERBS.contains(&last) || catch) || self.words.at(open) != "(" {
            return;
        }
        let Some(first) = self.words.arguments(open).into_iter().next() else {
            return;
        };
        let end = self.words.behind(open) + 1;
        // Other attributes, `pub async fn`.
        let name = (end..(end + 80).min(self.words.count()))
            .take_while(|&at| !matches!(self.words.at(at), "{" | ";"))
            .find(|&at| self.words.at(at) == "fn")
            .map(|at| at + 1);
        let Some(name) = name else { return };
        let word = self.words.at(name);
        let line = self.words.line(name);
        let mut known = (0_u32..).zip(&self.facts.symbols);
        let symbol = known
            .find(|(_, it)| *it.name == *word && (it.line..=it.end_line).contains(&line))
            .map(|(at, _)| at);
        let Some(symbol) = symbol else { return };
        let holder = format!("fn:{symbol}");
        self.parts.names(&holder, symbol);
        let (kind, address) = if catch {
            ("catch".to_owned(), self.words.at(first.start).to_owned())
        } else {
            let Some(text) = self.text(&first) else {
                return;
            };
            (
                last.to_ascii_uppercase(),
                text.split('?').next().unwrap_or(text).to_owned(),
            )
        };
        let handler = Named {
            path: word.to_owned(),
            scope: self.facts.symbols[symbol as usize].parent,
            line,
        };
        let lines = self.words.line(at)..line;
        self.parts.operation(
            self.facts,
            Operation {
                kind: &kind,
                path: &address,
                holder: &holder,
                handler: Some(handler),
                guards: Vec::new(),
                note: String::new(),
                lines,
            },
        );
    }

    /// `#[derive(Subcommand)] enum Commands { Task { .. }, Sync(Args) }`.
    fn commands(&mut self) {
        for at in 0..self.words.count() {
            if self.words.at(at) != "derive" || self.words.at(at + 1) != "(" {
                continue;
            }
            let end = self.words.behind(at + 1);
            let derives = |name: &str| (at + 2..end).any(|at| self.words.at(at) == name);
            let (parser, tree) = (derives("Parser"), derives("Subcommand"));
            // `#[derive(Args)] struct StashArgs { #[command(subcommand)] command: .. }`
            if !parser && !tree && !derives("Args") {
                continue;
            }
            // Attributes between the derive and the declaration.
            let mut next = end + 1;
            let mut name = None;
            let mut style = "kebab-case";
            while self.words.at(next) == "#" {
                let close = self.words.behind(next + 1);
                name = self.stated("name", next + 1..close).or(name);
                style = self.stated("rename_all", next + 1..close).unwrap_or(style);
                next = close;
            }
            let head = (next..next + 6).find(|&at| matches!(self.words.at(at), "enum" | "struct"));
            let Some(head) = head else { continue };
            let word = self.words.at(head + 1);
            let line = self.words.line(head + 1);
            let mut known = (0_u32..).zip(&self.facts.symbols);
            let Some((symbol, _)) =
                known.find(|(_, it)| *it.name == *word && (it.line..=it.end_line).contains(&line))
            else {
                continue;
            };
            let holder = format!("type:{symbol}");
            self.parts.names(&holder, symbol);
            if parser {
                self.parts.root(&holder);
                if let Some(name) = name {
                    self.parts.own(&holder, name);
                }
            }
            let open =
                (head..self.words.count()).find(|&at| matches!(self.words.at(at), "{" | ";"));
            let Some(open) = open.filter(|&at| self.words.at(at) == "{") else {
                continue;
            };
            for part in self.words.arguments(open) {
                if self.words.at(head) == "enum" {
                    self.variant(&holder, word, style, part);
                } else {
                    self.subcommands(&holder, part);
                }
            }
        }
    }

    /// `name = "sync"` of an attribute.
    fn stated(&self, key: &str, range: Range<usize>) -> Option<&'t str> {
        range
            .clone()
            .find(|&at| self.words.at(at) == key && self.words.at(at + 1) == "=")
            .and_then(|at| self.text(&(at + 2..at + 3)))
    }

    /// A field with `#[command(subcommand)]`: the commands of its type hang here.
    fn subcommands(&mut self, holder: &str, field: Range<usize>) {
        let marks = |at: usize| matches!(self.words.at(at), "subcommand" | "flatten");
        let marked = field.clone().any(marks);
        let sign = field.clone().rev().find(|&at| {
            self.words.at(at) == ":"
                && self.words.before(at, 1) != ":"
                && self.words.at(at + 1) != ":"
        });
        if let Some(sign) = sign.filter(|_| marked) {
            // `Option<Commands>`
            let kind = (sign + 1..field.end)
                .rev()
                .find(|&at| self.words.is_word(at));
            if let Some(kind) = kind {
                let named = self.named(kind);
                self.parts.mount_named(holder, "", &named);
            }
        }
    }

    fn variant(&mut self, holder: &str, tree: &str, style: &str, part: Range<usize>) {
        let mut at = part.start;
        let mut name = None;
        while self.words.at(at) == "#" {
            let close = self.words.behind(at + 1);
            name = self.stated("name", at + 1..close).or(name);
            // `#[command(external_subcommand)]` takes what no command is.
            if (at..close).any(|at| self.words.at(at) == "external_subcommand") {
                return;
            }
            at = close;
        }
        if !self.words.is_word(at) {
            return;
        }
        let variant = self.words.at(at);
        let command = name.map_or_else(|| cased(variant, style), str::to_owned);
        let body = at + 1..part.end;
        if body.clone().any(|at| self.words.at(at) == "subcommand") {
            let inner = self.nameless();
            self.parts.mount(holder, &command, &inner);
            for field in self.words.arguments(at + 1) {
                self.subcommands(&inner, field);
            }
            return;
        }
        // `Stash(StashArgs)`: the commands of its arguments hang below it.
        if self.words.at(at + 1) == "(" && self.words.is_word(at + 2) {
            let inner = self.nameless();
            self.parts.mount(holder, &command, &inner);
            let named = self.named(at + 2);
            self.parts.mount_named(&inner, "", &named);
        }
        // `Commands::Sync(args) => sync(args)`; with several of them nothing says which one runs.
        let arrow_of = |arm: usize| {
            let end = (arm + 40).min(self.words.count());
            let mut next = arm + 1;
            if self.words.opens(next) {
                next = self.words.behind(next);
            }
            (next..end)
                .take_while(|&at| !matches!(self.words.at(at), "," | ";" | "}" | "{"))
                .find(|&at| self.words.at(at) == "=" && self.words.at(at + 1) == ">")
        };
        let arms = (0..self.words.count()).filter(|&at| {
            self.words.at(at) == variant
                && self.words.before(at, 1) == ":"
                && matches!(self.words.before(at, 3), word if word == tree || word == "Self")
                && arrow_of(at).is_some()
        });
        let arms: Vec<usize> = arms.collect();
        let arm = arms.first().copied().filter(|_| arms.len() == 1);
        let handler = arm.and_then(|arm| {
            let arrow = arrow_of(arm)?;
            let start = (arrow + 2..arrow + 12).find(|&at| {
                self.words.is_word(at) && !matches!(self.words.at(at), "return" | "match" | "await")
            })?;
            let (_, open) = self.path(start);
            (self.words.at(open) == "(").then(|| self.named(start))
        });
        let line = self.words.line(at);
        self.parts.operation(
            self.facts,
            Operation {
                kind: "command",
                path: &command,
                holder,
                handler,
                guards: Vec::new(),
                note: String::new(),
                lines: line..self.words.line(part.end - 1),
            },
        );
    }
}

/// The name of a variant as clap writes it.
fn cased(name: &str, style: &str) -> String {
    let kebab = kebab(name);
    match style {
        "snake_case" => kebab.replace('-', "_"),
        "lowercase" | "lower" => name.to_lowercase(),
        "UPPERCASE" | "upper" => name.to_uppercase(),
        "SCREAMING_SNAKE_CASE" => kebab.replace('-', "_").to_uppercase(),
        "PascalCase" | "verbatim" => name.to_owned(),
        _ => kebab,
    }
}
