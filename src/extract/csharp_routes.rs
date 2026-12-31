//! Addresses of minimal APIs in ASP.NET Core and commands of System.CommandLine
//! (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok};
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts, adopt};
use super::routes::CONSTANT;
use crate::domain::facts::{Facts, SymKind};
use crate::domain::hash::FastMap;
use std::ops::Range;

const VERBS: [(&str, &str); 7] = [
    ("MapGet", "GET"),
    ("MapPost", "POST"),
    ("MapPut", "PUT"),
    ("MapPatch", "PATCH"),
    ("MapDelete", "DELETE"),
    ("Map", "ANY"),
    ("MapFallback", "ANY"),
];
/// Types of parameters that are routers.
const ROUTERS: [&str; 4] = [
    "IEndpointRouteBuilder",
    "RouteGroupBuilder",
    "WebApplication",
    "IApplicationBuilder",
];

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    if ![
        "MapGet",
        "MapMethods",
        "UseEndpoints",
        "MapPost",
        "MapPut",
        "MapDelete",
        "MapPatch",
        "MapGroup",
        "WebApplication",
        "IEndpointRouteBuilder",
    ]
    .iter()
    .any(|word| states(word))
    {
        return;
    }
    let mut reader = Reader {
        words: Paired::new(source, Lexer::new_cs(source.as_bytes())),
        scopes: Scopes::new(spans),
        routers: FastMap::default(),
        parts: Parts::default(),
        facts,
        made: 0,
    };
    reader.read();
    let Reader { mut parts, .. } = reader;
    parts.keep_slash();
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
        let text = self.words.at(given.start);
        matches!(token.kind, Tok::Str | Tok::RawStr)
            .then(|| text.trim_start_matches(['@', '$']).trim_matches('"'))
    }

    /// `"/items"`, `Routes.Items`; what the program computes stands in braces.
    fn address(&self, given: &Range<usize>) -> String {
        if let Some(text) = self.text(given) {
            return text.to_owned();
        }
        let path = self.named(given.start).path;
        match given.len() == path.split('.').count() * 2 - 1 {
            true => format!("{CONSTANT}{path}{CONSTANT}"),
            false => format!("{{{path}}}"),
        }
    }

    fn named(&self, at: usize) -> Named {
        let mut end = at;
        while self.words.at(end + 1) == "." && self.words.is_word(end + 2) {
            end += 2;
        }
        Named {
            path: (at..=end).map(|at| self.words.at(at)).collect(),
            scope: self.scopes.at(self.words.start(at)),
            line: self.words.line(at),
        }
    }

    fn router(&self, at: usize) -> Option<String> {
        if !self.words.is_word(at) || self.words.before(at, 1) == "." {
            return None;
        }
        let name = self.words.at(at);
        [self.function(at), None]
            .into_iter()
            .find_map(|scope| self.routers.get(&(scope, name)).cloned())
    }

    fn read(&mut self) {
        let mut at = 0;
        while at < self.words.count() {
            self.parameter(at);
            // `var app = builder.Build();`
            if self.words.at(at) == "=" && self.words.is_word(at.saturating_sub(1)) {
                let end = (at..self.words.count())
                    .find(|&at| self.words.at(at) == ";")
                    .unwrap_or(at);
                let builds =
                    end >= 4 && self.words.at(end - 3) == "Build" && self.words.at(end - 4) == ".";
                let creates = self.words.at(at + 1) == "WebApplication"
                    && matches!(self.words.at(at + 3), "Create");
                if builds || creates {
                    let name = self.words.at(at - 1);
                    let scope = self.function(at);
                    let holder = holder_name(scope, name);
                    self.routers.insert((scope, name), holder.clone());
                    self.parts.root(&holder);
                }
            }
            // `app.UseEndpoints(endpoints => { endpoints.MapGet(..) })`
            if self.words.at(at) == "UseEndpoints" && self.words.is_word(at + 2) {
                let (scope, name) = (self.function(at), self.words.at(at + 2));
                let holder = self.nameless();
                self.parts.root(&holder);
                self.routers.insert((scope, name), holder);
            }
            if self.words.at(at + 1) == "."
                && let Some(holder) = self.router(at)
            {
                let made = self.chain(&holder, at + 1);
                let name = at.saturating_sub(2);
                if made != holder && self.words.before(at, 1) == "=" && self.words.is_word(name) {
                    let scope = self.function(at);
                    self.routers.insert((scope, self.words.at(name)), made);
                }
            }
            at += 1;
        }
    }

    /// `this IEndpointRouteBuilder routes`.
    fn parameter(&mut self, at: usize) {
        let typed = ROUTERS.contains(&self.words.at(at))
            && self.words.is_word(at + 1)
            && matches!(self.words.at(at + 2), "," | ")");
        if !typed {
            return;
        }
        let line = self.words.line(at);
        // An expression body starts behind the parameters: its method by the line.
        let known = (0_u32..).zip(&self.facts.symbols);
        let method = known
            .filter(|(_, it)| {
                it.kind() == SymKind::Method && (it.line..=it.end_line).contains(&line)
            })
            .map(|(at, _)| at)
            .last();
        if let Some(method) = method {
            let name = self.words.at(at + 1);
            let holder = holder_name(Some(method), name);
            self.routers.insert((Some(method), name), holder.clone());
            self.parts.function(&holder, method);
        }
    }

    /// The calls on a router one after the other; returns the router that they end with.
    fn chain(&mut self, holder: &str, at: usize) -> String {
        let mut holder = holder.to_owned();
        let mut at = at;
        while self.words.at(at) == "." && self.words.is_word(at + 1) {
            let method = self.words.at(at + 1);
            let mut open = at + 2;
            let mut types = None;
            if self.words.at(open) == "<" {
                types = Some(open + 1);
                let near = (open..(open + 30).min(self.words.count()))
                    .find(|&at| self.words.at(at) == "(");
                let Some(found) = near else { return holder };
                open = found;
            }
            if self.words.at(open) != "(" {
                return holder;
            }
            let end = self.words.behind(open);
            let given = self.words.arguments(open);
            let verb = VERBS
                .iter()
                .find(|(name, _)| *name == method)
                .map(|(_, verb)| *verb);
            if let (Some(verb), [path, handler, ..]) = (verb, given.as_slice()) {
                if self.text(path).is_some() || self.words.is_word(path.start) {
                    let path = self.address(path);
                    // What follows guards this address alone.
                    let (guards, behind) = self.after(end);
                    self.operation(&holder, verb, &path, handler.clone(), guards, at + 1..end);
                    at = behind;
                    continue;
                }
            } else if let ("MapMethods", [path, verbs, handler, ..]) = (method, given.as_slice()) {
                // `MapMethods("/x", new[] { "GET", "HEAD" }, handler)`
                let path = self.address(path);
                let (guards, behind) = self.after(end);
                let verbs = verbs.clone().filter_map(|at| self.text(&(at..at + 1)));
                for verb in verbs.collect::<Vec<_>>() {
                    let call = at + 1..end;
                    self.operation(&holder, verb, &path, handler.clone(), guards.clone(), call);
                }
                at = behind;
                continue;
            } else if method == "MapGroup" {
                let prefix = given.first().map_or(String::new(), |it| self.address(it));
                let inner = self.nameless();
                self.parts.mount(&holder, &prefix, &inner);
                let (guards, behind) = self.after(end);
                for guard in guards {
                    self.parts.guard_all(&inner, &guard);
                }
                holder = inner;
                at = behind;
                continue;
            } else if method == "UseMiddleware"
                && let Some(types) = types
            {
                let named = self.named(types);
                self.parts.guard(&holder, &named, "");
            } else if method.starts_with("Require") {
                // `group.RequireAuthorization();`
                let named = Named {
                    path: method.to_owned(),
                    scope: None,
                    line: self.words.line(at + 1),
                };
                self.parts.guard_all(&holder, &named);
            } else if method == "AddEndpointFilter"
                && let Some(types) = types
            {
                let named = self.named(types);
                self.parts.guard_all(&holder, &named);
            } else if method.starts_with("Map")
                && !matches!(method, "MapControllers" | "MapRazorPages" | "MapHub")
            {
                // An extension method registers with the router.
                let named = Named {
                    path: method.to_owned(),
                    scope: self.scopes.at(self.words.start(at + 1)),
                    line: self.words.line(at + 1),
                };
                self.parts.mount_named(&holder, "", &named);
            }
            at = end;
        }
        holder
    }

    /// `.RequireAuthorization().AddEndpointFilter<Audit>()` behind a registration.
    fn after(&self, at: usize) -> (Vec<Named>, usize) {
        let mut found = Vec::new();
        let mut at = at;
        while self.words.at(at) == "." && self.words.is_word(at + 1) {
            let method = self.words.at(at + 1);
            let mut open = at + 2;
            if self.words.at(open) == "<" {
                if matches!(method, "AddEndpointFilter") {
                    found.push(self.named(open + 1));
                }
                let near = (open..(open + 30).min(self.words.count()))
                    .find(|&at| self.words.at(at) == "(");
                let Some(next) = near else { break };
                open = next;
            } else if method == "AllowAnonymous" {
                found.push(Named {
                    path: "^RequireAuthorization".to_owned(),
                    scope: None,
                    line: self.words.line(at + 1),
                });
            } else if method.starts_with("Require") {
                found.push(Named {
                    path: method.to_owned(),
                    scope: None,
                    line: self.words.line(at + 1),
                });
            }
            if self.words.at(open) != "(" || method.starts_with("Map") {
                break;
            }
            at = self.words.behind(open);
        }
        (found, at)
    }

    fn operation(
        &mut self,
        holder: &str,
        verb: &str,
        path: &str,
        handler: Range<usize>,
        guards: Vec<Named>,
        call: Range<usize>,
    ) {
        let code = handler.clone().any(|at| {
            matches!(self.words.at(at), "=>" | "delegate")
                || self.words.at(at) == "=" && self.words.at(at + 1) == ">"
        });
        let named = (!code && self.words.is_word(handler.start)).then(|| self.named(handler.start));
        let around = self.scopes.at(self.words.start(call.start));
        let lines = self.words.line(call.start)..self.words.line(call.end - 1);
        let symbol = self.parts.operation(
            self.facts,
            Operation {
                kind: verb,
                path,
                holder,
                handler: named,
                guards,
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

/// Routers of a function are told apart from those of the file.
fn holder_name(scope: Option<u32>, name: &str) -> String {
    scope.map_or_else(|| name.to_owned(), |scope| format!("{scope}:{name}"))
}
