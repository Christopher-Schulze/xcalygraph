//! What Elixir programs register: the routes of Phoenix with their pipelines, jobs of Oban
//! (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok};
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts};
use crate::domain::facts::Facts;
use crate::domain::hash::FastMap;
use std::ops::Range;

const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "options", "head"];
/// Actions of `resources` with their verb and what follows the name.
const ACTIONS: [(&str, &str, &str); 7] = [
    ("index", "GET", ""),
    ("new", "GET", "/new"),
    ("create", "POST", ""),
    ("show", "GET", "/:{}"),
    ("edit", "GET", "/:{}/edit"),
    ("update", "PUT", "/:{}"),
    ("delete", "DELETE", "/:{}"),
];

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let router = states(":router") || states("Phoenix.Router");
    let oban = states("Oban.Worker");
    if !router && !oban {
        return;
    }
    let mut reader = Reader {
        words: Paired::new(source, Lexer::new_el(source.as_bytes())),
        scopes: Scopes::new(spans),
        parts: Parts::default(),
        facts,
        pipelines: FastMap::default(),
    };
    if router {
        reader.parts.root("router");
        reader.pipelines();
        reader.routes(0..reader.words.count(), &Place::default());
    }
    if oban {
        reader.worker();
    }
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

#[derive(Clone, Default)]
struct Place {
    path: String,
    /// `ShopWeb.` in front of the controllers.
    alias: String,
    guards: Vec<Named>,
}

struct Reader<'t, 'f> {
    words: Paired<'t>,
    scopes: Scopes<'f>,
    parts: Parts,
    facts: &'f mut Facts,
    /// The plugs of each pipeline.
    pipelines: FastMap<&'t str, Vec<Named>>,
}

impl<'t> Reader<'t, '_> {
    fn is_end(&self, at: usize) -> bool {
        at >= self.words.count() || matches!(self.words.at(at), "\n" | ";")
    }

    fn starts(&self, at: usize) -> bool {
        self.words.is_word(at) && (at == 0 || self.is_end(at - 1) || self.words.at(at - 1) == "do")
    }

    /// `"/orders"`, `:show`.
    fn text(&self, at: usize) -> Option<&'t str> {
        let token = self.words.tokens.get(at)?;
        if matches!(token.kind, Tok::Str | Tok::RawStr) {
            return Some(self.words.at(at).trim_matches('"'));
        }
        if self.words.at(at) == ":" && self.words.is_word(at + 1) {
            return Some(self.words.at(at + 1));
        }
        self.words
            .at(at)
            .strip_prefix(':')
            .filter(|text| !text.is_empty())
    }

    /// `ShopWeb.OrderController`.
    fn module(&self, at: usize) -> Option<String> {
        if !self.words.is_word(at) || !self.words.at(at).starts_with(char::is_uppercase) {
            return None;
        }
        let mut end = at;
        while self.words.at(end + 1) == "." && self.words.is_word(end + 2) {
            end += 2;
        }
        Some((at..=end).map(|at| self.words.at(at)).collect())
    }

    /// The end of the statement at `at` without its block, and the block.
    fn statement(&self, at: usize) -> (usize, Option<Range<usize>>) {
        let mut end = at;
        while !self.is_end(end) {
            match self.words.at(end) {
                "(" | "[" | "{" => end = self.words.behind(end),
                "do" if self.words.at(end + 1) != ":" => {
                    return (end, Some(end + 1..self.block_end(end)));
                }
                "," if self.is_end(end + 1) => {
                    end += 1;
                    while end < self.words.count() && self.is_end(end) {
                        end += 1;
                    }
                }
                _ => end += 1,
            }
        }
        (end, None)
    }

    fn block_end(&self, at: usize) -> usize {
        let mut depth = 0_usize;
        for next in at..self.words.count() {
            match self.words.at(next) {
                "do" if self.words.at(next + 1) != ":" => depth += 1,
                "fn" => depth += 1,
                "end" => {
                    depth -= 1;
                    if depth == 0 {
                        return next + 1;
                    }
                }
                _ => {}
            }
        }
        self.words.count()
    }

    fn named(&self, path: String, at: usize) -> Named {
        Named {
            path,
            scope: self.scopes.at(self.words.start(at)),
            line: self.words.line(at),
        }
    }

    /// `pipeline :api do plug :accepts, ["json"]; plug ShopWeb.Auth end`.
    fn pipelines(&mut self) {
        for at in 0..self.words.count() {
            if self.words.at(at) != "pipeline" || !self.starts(at) {
                continue;
            }
            let (Some(name), (_, Some(block))) = (self.text(at + 1), self.statement(at)) else {
                continue;
            };
            let mut plugs = Vec::new();
            for plug in block.filter(|&at| self.words.at(at) == "plug" && self.starts(at)) {
                let open = plug + 1 + usize::from(self.words.at(plug + 1) == "(");
                if let Some(module) = self.module(open) {
                    plugs.push(self.named(format!("{module}.call"), open));
                } else if let Some(name) = self.text(open) {
                    plugs.push(self.named(name.to_owned(), open));
                }
            }
            self.pipelines.insert(name, plugs);
        }
    }

    fn routes(&mut self, range: Range<usize>, place: &Place) {
        let mut place = place.clone();
        let mut at = range.start;
        while at < range.end {
            if !self.starts(at) {
                at += 1;
                continue;
            }
            let word = self.words.at(at);
            let (end, block) = self.statement(at);
            let first = at + 1 + usize::from(self.words.at(at + 1) == "(");
            let parts: Vec<Range<usize>> = self.words.parts(first..end);
            let path = parts.first().and_then(|it| self.text(it.start));
            match word {
                "scope" => {
                    let mut inner = place.clone();
                    if let Some(path) = path {
                        inner.path = format!("{}/{}", place.path, path.trim_matches('/'));
                    }
                    for part in &parts {
                        let start = part
                            .clone()
                            .find(|&at| !self.is_end(at))
                            .unwrap_or(part.start);
                        let named =
                            self.words.at(start) == "alias" && self.words.at(start + 1) == ":";
                        if let Some(module) = self.module(if named { start + 2 } else { start }) {
                            inner.alias = format!("{}{module}.", place.alias);
                        } else if self.words.at(start) == "path" && self.words.at(start + 1) == ":"
                        {
                            let path = self.text(start + 2).unwrap_or("");
                            inner.path = format!("{}/{}", place.path, path.trim_matches('/'));
                        }
                    }
                    if let Some(block) = block {
                        self.routes(block.clone(), &inner);
                        at = block.end;
                        continue;
                    }
                }
                "pipe_through" => {
                    let names = (first..end).filter_map(|at| self.text(at));
                    for name in names.collect::<Vec<_>>() {
                        if let Some(plugs) = self.pipelines.get(name) {
                            place.guards.extend(plugs.iter().cloned());
                        } else {
                            place.guards.push(self.named(name.to_owned(), at));
                        }
                    }
                }
                "resources" => {
                    if let (Some(path), Some(controller)) =
                        (path, parts.get(1).and_then(|it| self.module(it.start)))
                    {
                        let inner = self.resource(path, &controller, &parts[2..], &place, at);
                        if let Some(block) = block {
                            self.routes(block.clone(), &inner);
                            at = block.end;
                            continue;
                        }
                    }
                }
                "live" => {
                    if let (Some(path), Some(module)) =
                        (path, parts.get(1).and_then(|it| self.module(it.start)))
                    {
                        self.route("GET", path, &format!("{module}.mount"), &place, at, "live");
                    }
                }
                "forward" => {
                    if let (Some(path), Some(module)) =
                        (path, parts.get(1).and_then(|it| self.module(it.start)))
                    {
                        self.route("ANY", path, &format!("{module}.call"), &place, at, "");
                    }
                }
                verb if VERBS.contains(&verb) => {
                    let action = parts.get(2).and_then(|it| self.text(it.start));
                    if let (Some(path), Some(module), Some(action)) = (
                        path,
                        parts.get(1).and_then(|it| self.module(it.start)),
                        action,
                    ) {
                        self.route(
                            &verb.to_ascii_uppercase(),
                            path,
                            &format!("{module}.{action}"),
                            &place,
                            at,
                            "",
                        );
                    }
                }
                _ => {
                    // `defmodule .. do`, `if Mix.env() == :dev do`, `live_session :user do`
                    if let Some(block) = block.filter(|_| word != "pipeline") {
                        at = block.start;
                        continue;
                    }
                }
            }
            at = end.max(at + 1);
        }
    }

    fn route(
        &mut self,
        verb: &str,
        path: &str,
        handler: &str,
        place: &Place,
        at: usize,
        note: &str,
    ) {
        let address = format!("{}/{}", place.path, path.trim_start_matches('/'));
        let line = self.words.line(at);
        let handler = Named {
            path: format!("{}{handler}", place.alias),
            scope: None,
            line,
        };
        self.parts.operation(
            self.facts,
            Operation {
                kind: verb,
                path: &address,
                holder: "router",
                handler: Some(handler),
                guards: place.guards.clone(),
                note: note.to_owned(),
                lines: line..line,
            },
        );
    }

    fn resource(
        &mut self,
        path: &str,
        controller: &str,
        options: &[Range<usize>],
        place: &Place,
        at: usize,
    ) -> Place {
        let of = |name: &str| {
            let option = options.iter().find_map(|it| {
                let start = it.clone().find(|&at| !self.is_end(at))?;
                (self.words.at(start) == name && self.words.at(start + 1) == ":")
                    .then_some(start + 2..it.end)
            });
            option.map(|value| value.filter_map(|at| self.text(at)).collect::<Vec<_>>())
        };
        let (only, except) = (of("only"), of("except").unwrap_or_default());
        let parameter = of("param")
            .and_then(|texts| texts.first().copied())
            .unwrap_or("id");
        // `singleton: true`: the one resource that the address means.
        let singleton = options.iter().any(|it| {
            let start = it.clone().find(|&at| !self.is_end(at)).unwrap_or(it.start);
            self.words.at(start) == "singleton" && self.words.at(start + 2) == "true"
        });
        for (action, verb, rest) in ACTIONS {
            let listed = only.as_ref().is_none_or(|only| only.contains(&action));
            if listed && !except.contains(&action) && !(singleton && action == "index") {
                let rest = match singleton {
                    true => rest.replace("/:{}", ""),
                    false => rest.replace("{}", parameter),
                };
                let address = format!("{path}{rest}");
                self.route(
                    verb,
                    &address,
                    &format!("{controller}.{action}"),
                    place,
                    at,
                    "",
                );
            }
        }
        // `/orders/:order_id` for what stands inside.
        let last = path.trim_matches('/').rsplit('/').next().unwrap_or("");
        let single = last.strip_suffix("ies").map_or_else(
            || last.strip_suffix('s').unwrap_or(last).to_owned(),
            |stem| format!("{stem}y"),
        );
        let base = format!("{}/{}", place.path, path.trim_matches('/'));
        Place {
            path: match singleton {
                true => base,
                false => format!("{base}/:{single}_{parameter}"),
            },
            ..place.clone()
        }
    }

    /// `use Oban.Worker, queue: :mail`: a module with `perform`.
    fn worker(&mut self) {
        for at in 0..self.words.count() {
            if self.words.at(at) != "use"
                || !self.starts(at)
                || self.module(at + 1).as_deref() != Some("Oban.Worker")
            {
                continue;
            }
            let Some(symbol) = self.scopes.at(self.words.start(at)) else {
                continue;
            };
            let own = &self.facts.symbols[symbol as usize];
            let (name, line) = (own.name.to_string(), self.words.line(at));
            self.parts.root("jobs");
            let handler = self.named(format!("{name}.perform"), at);
            self.parts.operation(
                self.facts,
                Operation {
                    kind: "job",
                    path: &name,
                    holder: "jobs",
                    handler: Some(handler),
                    guards: Vec::new(),
                    note: String::new(),
                    lines: line..line,
                },
            );
        }
    }
}
