//! What Swift programs register: addresses with Vapor, commands with ArgumentParser
//! (`src/extract/registrations.rs`).

use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::paired::Paired;
use super::registrations::{Named, Operation};
use super::route_reader::{RouteReader, kebab, plain};
use crate::domain::facts::Facts;
use std::ops::Range;

const VERBS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
/// The application of Vapor, of which a program has one.
const APPLICATION: &str = "*vapor";

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let (vapor, commands) = (states("import Vapor"), states("import ArgumentParser"));
    if !vapor && !commands {
        return;
    }
    let words = Paired::new(source, Lexer::new_sw(source.as_bytes()));
    let mut reader = Reader {
        of: RouteReader::new(&words, spans, facts),
    };
    if vapor {
        reader.routes();
    }
    if commands {
        reader.commands();
    }
    reader.of.store();
}

struct Reader<'t, 'f> {
    of: RouteReader<'t, 'f>,
}

impl Reader<'_, '_> {
    fn routes(&mut self) {
        let words = self.of.words;
        let mut at = 0;
        while at < words.count() {
            self.parameter(at);
            if let Some(holder) = self.of.router(at).filter(|_| words.at(at + 1) == ".") {
                let (made, end) = self.chain(holder, at);
                self.bound(at, &made);
                at = end.max(at + 1);
                continue;
            }
            // `try routes(app)`
            if words.is_word(at) && words.at(at + 1) == "(" && words.before(at, 1) != "func" {
                let given = words.arguments(at + 1);
                let first = given
                    .first()
                    .map(|it| it.start + 2 * usize::from(words.at(it.start + 1) == ":"));
                let last = given.first().map(|it| it.end - 1);
                if let Some(router) = first
                    .filter(|_| first == last)
                    .and_then(|at| self.of.router(at))
                {
                    let mut named = self.of.named(at);
                    if words.before(at, 1) == "." && words.is_word(at.saturating_sub(2)) {
                        named.path = format!("{}.{}", words.before(at, 2), named.path);
                    }
                    self.of.parts.mount_named(&router, "", &named);
                }
            }
            at += 1;
        }
    }

    /// `let orders = routes.grouped("orders")`.
    fn bound(&mut self, at: usize, holder: &str) {
        let words = self.of.words;
        let mut sign = at;
        while matches!(words.before(sign, 1), "try" | "await" | "!" | "?") {
            sign -= 1;
        }
        if words.before(sign, 1) == "=" && words.is_word(sign.saturating_sub(2)) {
            self.of.declare(sign - 2, holder);
        }
    }

    /// `_ app: Application`, `routes: RoutesBuilder`, `router: Router` of Vapor 3.
    fn parameter(&mut self, at: usize) {
        let words = self.of.words;
        let kind = words.at(at + 2 + 2 * usize::from(words.at(at + 3) == "."));
        if words.at(at + 1) != ":" || !matches!(kind, "Application" | "RoutesBuilder" | "Router") {
            return;
        }
        let Some(function) = self.of.function(at) else {
            return;
        };
        let holder = format!("{function}:{}", words.at(at));
        self.of.declare(at, &holder);
        self.of.parts.function(&holder, function);
        match kind {
            "Application" => {
                self.of.parts.root(APPLICATION);
                self.of.parts.mount(APPLICATION, "", &holder);
            }
            "Router" => self.of.parts.either(&holder),
            _ => {}
        }
        // `struct Orders: RouteCollection { func boot(routes:) }`: named by its type.
        if *self.of.facts.symbols[function as usize].name == *"boot"
            && let Some(class) = self.of.class(at)
        {
            self.of.parts.names(&holder, class);
        }
    }

    /// Path components of arguments without a label: `"orders", ":id"`, `.parameter("id")`.
    fn path(&self, given: &[Range<usize>]) -> Option<String> {
        let words = self.of.words;
        let mut path = String::new();
        for part in given.iter().filter(|part| words.at(part.start + 1) != ":") {
            let text = match self.of.text(part.start) {
                Some(text) => text.to_owned(),
                None if words.at(part.start) == "." => {
                    let text = self.of.text(part.start + 3).unwrap_or("");
                    match words.at(part.start + 1) {
                        "parameter" => format!(":{text}"),
                        "constant" => text.to_owned(),
                        "catchall" => "**".to_owned(),
                        "anything" => "*".to_owned(),
                        // `.POST`
                        _ => continue,
                    }
                }
                // `Todo.parameter` of Vapor 3
                None if words.is_word(part.start) => {
                    format!("{{{}}}", self.of.named(part.start).path)
                }
                None => return None,
            };
            path.push('/');
            path.push_str(text.trim_matches('/'));
        }
        Some(path)
    }

    /// `Auth()`, `User.guardMiddleware()`: what a group runs first.
    fn guards(&self, given: &[Range<usize>]) -> Vec<Named> {
        let words = self.of.words;
        let calls = given.iter().filter(|part| {
            words.is_word(part.start) && words.at(part.start + 1) != ":" && {
                let end = self.of.name_end(part.start);
                words.at(end + 1) == "(" || words.at(part.start).starts_with(char::is_lowercase)
            }
        });
        calls.map(|part| self.of.named(part.start)).collect()
    }

    /// The calls on a router; `grouped` goes on with a new one.
    fn chain(&mut self, holder: String, at: usize) -> (String, usize) {
        let words = self.of.words;
        let mut holder = holder;
        let mut at = at + 1;
        while words.at(at) == "." && words.is_word(at + 1) {
            let method = words.at(at + 1);
            // `app.middleware.use(Auth())`
            if method == "middleware" && words.at(at + 3) == "use" && words.at(at + 4) == "(" {
                for guard in self.guards(&words.arguments(at + 4)) {
                    self.of.parts.guard_all(APPLICATION, &guard);
                }
                return (holder, words.behind(at + 4));
            }
            let (given, behind) = match words.at(at + 2) {
                "(" => (words.arguments(at + 2), words.behind(at + 2)),
                "{" => (Vec::new(), at + 2),
                _ => return (holder, at + 1),
            };
            let block = (words.at(behind) == "{").then(|| behind..words.behind(behind));
            let end = block.as_ref().map_or(behind, |block| block.end);
            match method {
                "grouped" | "group" => {
                    let guards = self.guards(&given);
                    let paths: Vec<Range<usize>> = given
                        .iter()
                        .filter(|part| !words.is_word(part.start))
                        .cloned()
                        .collect();
                    let Some(path) = self.path(&paths) else {
                        return (holder, end);
                    };
                    let inner = self.of.nameless();
                    self.of.parts.mount(&holder, &path, &inner);
                    for guard in &guards {
                        self.of.parts.guard_all(&inner, guard);
                    }
                    if method == "grouped" {
                        holder = inner;
                    } else if let Some(block) = block {
                        // `{ order in`; the caller reads on inside.
                        if words.at(block.start + 2) == "in" {
                            self.of.declare(block.start + 1, &inner);
                        }
                        return (holder, block.start + 1);
                    }
                }
                "register" => {
                    let collection = given
                        .first()
                        .filter(|it| words.at(it.start) == "collection");
                    if let Some(collection) = collection.filter(|it| words.is_word(it.start + 2)) {
                        let named = self.of.named(collection.start + 2);
                        self.of.parts.mount_named(&holder, "", &named);
                    }
                }
                "webSocket" => self.answer("WS", &holder, &given, block, at + 1..end),
                "on" => {
                    if let Some(verb) = given.first().filter(|it| words.at(it.start) == ".") {
                        let verb = words.at(verb.start + 1);
                        self.answer(verb, &holder, &given[1..], block, at + 1..end);
                    }
                }
                verb if VERBS.contains(&verb) => {
                    self.answer(
                        &verb.to_ascii_uppercase(),
                        &holder,
                        &given,
                        block,
                        at + 1..end,
                    );
                }
                _ => return (holder, behind),
            }
            at = end;
        }
        (holder, at)
    }

    fn answer(
        &mut self,
        kind: &str,
        holder: &str,
        given: &[Range<usize>],
        block: Option<Range<usize>>,
        call: Range<usize>,
    ) {
        let words = self.of.words;
        let handler = given
            .iter()
            .find(|it| words.at(it.start) == "use" && words.at(it.start + 1) == ":");
        let handler = handler.filter(|it| words.is_word(it.start + 2)).map(|it| {
            let mut named = self.of.named(it.start + 2);
            if let Some(own) = named.path.strip_prefix("self.") {
                named.path = own.to_owned();
            }
            named
        });
        if handler.is_none() && block.is_none() {
            return;
        }
        if let Some(path) = self.path(given) {
            let made = Operation {
                handler,
                ..plain(holder, kind, &path)
            };
            self.of.register(made, block, call);
        }
    }

    /// `struct CancelTask: ParsableCommand { static let configuration = .. func run() }`.
    fn commands(&mut self) {
        let words = self.of.words;
        for at in 0..words.count() {
            // `Shop.main()` of a `main.swift`
            if words.at(at + 1) == "."
                && words.at(at + 2) == "main"
                && words.at(at + 3) == "("
                && words.is_word(at)
            {
                self.of.parts.root(&format!("@{}", words.at(at)));
            }
            if !matches!(words.at(at), "struct" | "class" | "enum")
                || !words.is_word(at + 1)
                || words.before(at, 1) == "."
            {
                continue;
            }
            let Some(open) = (at + 2..(at + 30).min(words.count())).find(|&at| words.at(at) == "{")
            else {
                continue;
            };
            let parses = (at + 2..open)
                .any(|at| matches!(words.at(at), "ParsableCommand" | "AsyncParsableCommand"));
            let Some(symbol) = self.of.class(open).filter(|_| parses) else {
                continue;
            };
            let (name, end) = (words.at(at + 1), words.behind(open));
            let holder = format!("type:{symbol}");
            self.of.parts.names(&holder, symbol);
            if (at.saturating_sub(4)..at)
                .any(|at| words.at(at) == "@" && words.at(at + 1) == "main")
            {
                self.of.parts.root(&holder);
            }
            // The body without the types inside of it.
            let mut inside = Vec::new();
            let mut next = open + 1;
            while next < end - 1 {
                inside.push(next);
                next = if words.opens(next) {
                    words.behind(next)
                } else {
                    next + 1
                };
            }
            let called = |name: &str| {
                let found = inside
                    .iter()
                    .find(|&&at| words.at(at) == name && words.at(at + 1) == "(");
                found.copied()
            };
            let configuration = called("CommandConfiguration").or_else(|| {
                // `static var configuration: CommandConfiguration { .init(..) }`
                (open..end).find(|&at| {
                    matches!(words.at(at), "CommandConfiguration" | "init")
                        && words.at(at + 1) == "("
                        && words.before(at, 1) != "func"
                })
            });
            let given = configuration.map_or(Vec::new(), |at| words.arguments(at + 1));
            let stated = |label: &str| {
                given
                    .iter()
                    .find(|it| words.at(it.start) == label)
                    .map(|it| it.start + 2..it.end)
            };
            let command = stated("commandName").and_then(|it| self.of.text(it.start));
            self.of
                .parts
                .own(&holder, &command.map_or_else(|| kebab(name), str::to_owned));
            for list in ["subcommands", "groupedSubcommands"] {
                let types = stated(list).into_iter().flatten().filter(|&at| {
                    words.is_word(at)
                        && words.at(at) != "self"
                        && words.before(at, 1) != "."
                        && words.at(at + 1) == "."
                });
                for child in types.collect::<Vec<_>>() {
                    let mut named = self.of.named(child);
                    named.path = named.path.trim_end_matches(".self").to_owned();
                    self.of.parts.mount_named(&holder, "", &named);
                }
            }
            let run = inside
                .iter()
                .find(|&&at| words.at(at) == "run" && words.before(at, 1) == "func");
            if let Some(&run) = run {
                let handler = Named {
                    path: format!("{name}.run"),
                    scope: self.of.facts.symbols[symbol as usize].parent,
                    line: words.line(run),
                };
                let made = Operation {
                    handler: Some(handler),
                    ..plain(&holder, "command", "")
                };
                self.of.register(made, None, at..at + 1);
            }
        }
    }
}
