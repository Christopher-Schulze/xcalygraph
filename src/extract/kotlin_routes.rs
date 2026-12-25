//! Addresses that Ktor answers: blocks inside of `routing { }` and functions that extend `Route`
//! (`src/extract/registrations.rs`).

use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::paired::Paired;
use super::registrations::{Named, Operation};
use super::route_reader::{RouteReader, plain};
use crate::domain::facts::Facts;
use crate::domain::hash::FastMap;
use std::ops::Range;

const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    if memchr::memmem::find(source.as_bytes(), b"io.ktor.server").is_none() {
        return;
    }
    let words = Paired::new(source, Lexer::new_kt(source.as_bytes()));
    let resources = resources(&words);
    let mut reader = Reader {
        of: RouteReader::new(&words, spans, facts),
        resources,
    };
    reader.read();
    reader.of.store();
}

/// `@Resource("/articles") class Articles { @Resource("new") class New(val parent: Articles) }`.
fn resources(words: &Paired<'_>) -> FastMap<String, String> {
    let mut found: FastMap<String, String> = FastMap::default();
    // The classes around with the end of their body.
    let mut around: Vec<(String, String, usize)> = Vec::new();
    for at in 0..words.count() {
        around.retain(|(_, _, end)| at < *end);
        if words.at(at) != "@" || words.at(at + 1) != "Resource" || words.at(at + 2) != "(" {
            continue;
        }
        let Some((_, path)) = words.quoted(at + 3) else {
            continue;
        };
        let behind = words.behind(at + 2);
        let Some(class) = (behind..behind + 6).find(|&at| words.at(at) == "class") else {
            continue;
        };
        let (mut name, mut address) = (words.at(class + 1).to_owned(), path.to_owned());
        if let Some((outer, above, _)) = around.last() {
            name = format!("{outer}.{name}");
            address = format!(
                "{}/{}",
                above.trim_end_matches('/'),
                path.trim_start_matches('/')
            );
        }
        let mut open = class + 2;
        if words.at(open) == "(" {
            open = words.behind(open);
        }
        if words.at(open) == "{" {
            around.push((name.clone(), address.clone(), words.behind(open)));
        }
        found.insert(name, address);
    }
    found
}

struct Reader<'t, 'f> {
    of: RouteReader<'t, 'f>,
    resources: FastMap<String, String>,
}

impl Reader<'_, '_> {
    fn read(&mut self) {
        let mut at = 0;
        while at < self.of.words.count() {
            let words = self.of.words;
            if words.at(at) == "routing" && words.at(at + 1) == "{" && words.before(at, 1) != "." {
                let holder = self.of.nameless();
                self.of.parts.root(&holder);
                let end = words.behind(at + 1);
                self.block(at + 2..end - 1, &holder, 0);
                at = end;
                continue;
            }
            // `fun Route.orders() {`
            let extends = matches!(words.at(at), "Route" | "Routing" | "Router")
                && words.before(at, 1) == "fun"
                && words.at(at + 1) == ".";
            if extends && let Some(function) = self.of.function(at) {
                let open = (at..words.count()).find(|&at| words.at(at) == "(");
                let open = open.map(|open| words.behind(open));
                let open = open.and_then(|from| (from..from + 8).find(|&at| words.at(at) == "{"));
                let Some(open) = open else {
                    at += 1;
                    continue;
                };
                let holder = self.of.nameless();
                self.of.parts.function(&holder, function);
                let end = words.behind(open);
                self.block(open + 1..end - 1, &holder, 0);
                at = end;
                continue;
            }
            at += 1;
        }
    }

    /// The address of a call, and the token behind its arguments: `get("/me")`, `get<Articles>`.
    fn address(&self, at: usize) -> Option<(String, usize)> {
        let words = self.of.words;
        match words.at(at + 1) {
            "{" => Some((String::new(), at + 1)),
            "(" => {
                let given = words.arguments(at + 1);
                let first = given.first()?;
                // `route(path = "/x")`
                let start = first.start + 2 * usize::from(words.at(first.start + 1) == "=");
                let path = match self.of.text(start) {
                    Some(text) if start + 1 == first.end => text.to_owned(),
                    _ if words.is_word(start) && self.of.name_end(start) + 1 == first.end => {
                        let name = self.of.named(start).path;
                        format!(
                            "{}{name}{}",
                            super::routes::CONSTANT,
                            super::routes::CONSTANT
                        )
                    }
                    _ => return None,
                };
                Some((path, words.behind(at + 1)))
            }
            "<" => {
                let end = self.of.name_end(at + 2);
                let known = self.resources.get(&self.of.named(at + 2).path)?;
                (words.at(end + 1) == ">").then(|| (known.clone(), end + 2))
            }
            _ => None,
        }
    }

    /// The statements of a block whose receiver is a route.
    fn block(&mut self, range: Range<usize>, holder: &str, depth: usize) {
        let words = self.of.words;
        let mut at = range.start;
        while at < range.end {
            if words.opens(at) {
                at = words.behind(at);
                continue;
            }
            let word = words.at(at);
            if !words.is_word(at)
                || matches!(words.before(at, 1), "." | "=" | ":" | "?")
                || depth > 24
            {
                at += 1;
                continue;
            }
            // The end of a call with its lambda.
            let mut open = at + 1;
            if words.at(open) == "(" {
                open = words.behind(open);
            }
            let body =
                |open: usize| (words.at(open) == "{").then(|| open + 1..words.behind(open) - 1);
            let mut end = at + 1;
            match word {
                "route" => {
                    if let Some((path, open)) = self.address(at)
                        && let Some(body) = body(open)
                    {
                        end = body.end + 1;
                        let inner = self.of.nameless();
                        self.of.parts.mount(holder, &path, &inner);
                        self.block(body, &inner, depth + 1);
                    }
                }
                "authenticate" | "rateLimit" | "authorize" => {
                    if let Some(body) = body(open) {
                        end = body.end + 1;
                        let texts = (at + 1..open).filter_map(|at| self.of.text(at));
                        let text =
                            texts.fold(word.to_owned(), |text, name| format!("{text} {name}"));
                        // Its name is one of the configuration.
                        let guard = Named {
                            path: format!("'{text}"),
                            scope: None,
                            line: words.line(at),
                        };
                        let inner = self.of.nameless();
                        self.of.parts.mount(holder, "", &inner);
                        self.of.parts.guard_all(&inner, &guard);
                        self.block(body, &inner, depth + 1);
                    }
                }
                "webSocket" | "sse" => end = self.answer(at, "WS", holder),
                verb if VERBS.contains(&verb) => {
                    end = self.answer(at, &verb.to_ascii_uppercase(), holder);
                }
                // `orders()`: a function that extends the route.
                _ if words.at(at + 1) == "(" && body(open).is_none() => {
                    let named = self.of.named(at);
                    self.of.parts.mount_named(holder, "", &named);
                    end = open;
                }
                _ => {
                    // `if (dev) { get("/debug") { } }`
                    if let Some(body) = body(open) {
                        end = body.end + 1;
                        self.block(body, holder, depth + 1);
                    }
                }
            }
            at = end;
        }
    }

    fn answer(&mut self, at: usize, kind: &str, holder: &str) -> usize {
        let words = self.of.words;
        let Some((path, open)) = self.address(at) else {
            return at + 1;
        };
        if words.at(open) == "{" {
            let end = words.behind(open);
            self.of
                .register(plain(holder, kind, &path), Some(open + 1..end - 1), at..end);
            return end;
        }
        // `get("/x", controller::show)`
        if words.at(at + 1) == "("
            && let [_, .., last] = words.arguments(at + 1).as_slice()
            && let Some(sign) = last
                .clone()
                .find(|&at| words.at(at) == "::" || words.at(at) == ":" && words.at(at + 1) == ":")
        {
            let name = sign + if words.at(sign) == "::" { 1 } else { 2 };
            let mut handler = self.of.named(name);
            if sign > last.start {
                handler.path = format!("{}.{}", words.at(sign - 1), handler.path);
            }
            let made = Operation {
                handler: Some(handler),
                ..plain(holder, kind, &path)
            };
            self.of.register(made, None, at..open);
        }
        open
    }
}
