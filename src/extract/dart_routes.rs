//! What Dart programs register: addresses with shelf_router, commands with args
//! (`src/extract/registrations.rs`).

use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::paired::Paired;
use super::registrations::{Named, Operation};
use super::route_reader::{RouteReader, plain};
use crate::domain::facts::Facts;
use std::ops::Range;

const VERBS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "head", "options", "all",
];

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let shelf = states("package:shelf");
    let commands = states("Command") && (states("extends") || states("addCommand"));
    if !shelf && !commands {
        return;
    }
    let words = Paired::new(source, Lexer::new_dart(source.as_bytes()));
    let mut reader = Reader {
        of: RouteReader::new(&words, spans, facts),
    };
    if shelf {
        reader.routes();
        reader.annotations();
    }
    if commands {
        reader.commands(states("package:args"));
    }
    reader.of.store();
}

fn verb(name: &str) -> String {
    match name {
        "all" => "ANY".to_owned(),
        name => name.to_ascii_uppercase(),
    }
}

struct Reader<'t, 'f> {
    of: RouteReader<'t, 'f>,
}

impl Reader<'_, '_> {
    fn routes(&mut self) {
        let words = self.of.words;
        let mut at = 0;
        while at < words.count() {
            let new =
                words.at(at) == "Router" && words.at(at + 1) == "(" && words.before(at, 1) != ".";
            let pipeline = words.at(at) == "Pipeline" && words.at(at + 1) == "(";
            let (holder, end) = if new || pipeline {
                let holder = self.of.nameless();
                self.of.parts.either(&holder);
                (holder, words.behind(at + 1))
            } else if let Some(holder) = self.of.router(at).filter(|_| words.at(at + 1) == ".") {
                (holder, at + 1)
            } else {
                at += 1;
                continue;
            };
            // `final router = Router()..get(..)`
            if words.before(at, 1) == "=" && words.is_word(at.saturating_sub(2)) {
                self.of.declare(at - 2, &holder);
            }
            let end = self.chain(&holder, end);
            if new
                && matches!(words.before(at, 1), "return" | ">")
                && let Some(function) = self.of.function(at)
            {
                self.of.parts.function(&holder, function);
            }
            at = end.max(at + 1);
        }
        // `return router;`
        for at in 0..words.count() {
            let back = words.at(at) == "return" && matches!(words.at(at + 2), ";" | ".");
            if back
                && let (Some(holder), Some(function)) =
                    (self.of.router(at + 1), self.of.function(at))
            {
                self.of.parts.function(&holder, function);
            }
        }
    }

    /// `.get(..)`, `..mount(..)`; a cascade stays with its router.
    fn chain(&mut self, holder: &str, at: usize) -> usize {
        let words = self.of.words;
        let mut at = at;
        while matches!(words.at(at), "." | "..") {
            let name = at + 1 + usize::from(words.at(at + 1) == ".");
            if words.at(name + 1) != "(" {
                return name + 1;
            }
            let given = words.arguments(name + 1);
            let end = words.behind(name + 1);
            let path = given.first().and_then(|it| self.of.text(it.start));
            match (words.at(name), given.as_slice()) {
                ("mount", [_, child]) => {
                    if let Some(path) = path {
                        self.mount(holder, path, child.clone());
                    }
                }
                ("addMiddleware", [guard]) if words.is_word(guard.start) => {
                    let guard = self.of.named(guard.start);
                    self.of.parts.guard_all(holder, &guard);
                }
                ("addHandler", [child]) => self.mount(holder, "", child.clone()),
                (method, [_, handler]) if VERBS.contains(&method) => {
                    if let Some(path) = path {
                        self.answer(&verb(method), holder, path, handler.clone(), name..end);
                    }
                }
                _ => {}
            }
            at = end;
        }
        at
    }

    /// `app.call`, `Orders().router.call`, `Orders().router`.
    fn mount(&mut self, holder: &str, prefix: &str, child: Range<usize>) {
        let words = self.of.words;
        if let Some(inner) = self.of.router(child.start) {
            self.of.parts.mount(holder, prefix, &inner);
        } else if words.is_word(child.start) {
            // The name without the arguments of a constructor.
            let mut path = String::new();
            let mut at = child.start;
            while at < child.end {
                if words.opens(at) {
                    at = words.behind(at);
                    continue;
                }
                path.push_str(words.at(at));
                at += 1;
            }
            let mut named = self.of.named(child.start);
            named.path = path.trim_end_matches(".call").to_owned();
            self.of.parts.mount_named(holder, prefix, &named);
        }
    }

    fn answer(
        &mut self,
        kind: &str,
        holder: &str,
        path: &str,
        handler: Range<usize>,
        call: Range<usize>,
    ) {
        let words = self.of.words;
        let code = words.at(handler.start) == "(";
        let named = (!code && words.is_word(handler.start)).then(|| self.of.named(handler.start));
        let made = Operation {
            handler: named,
            ..plain(holder, kind, path)
        };
        self.of.register(made, code.then_some(handler), call);
    }

    /// `@Route.get('/x') Response show(..)`, with the router that a generator makes of them.
    fn annotations(&mut self) {
        let words = self.of.words;
        for at in 0..words.count() {
            // `Router get router => _$OrdersRouter(this);`
            let made = words
                .at(at)
                .strip_prefix("_$")
                .and_then(|name| name.strip_suffix("Router"));
            if made.is_some()
                && let (Some(function), Some(class)) = (self.of.function(at), self.of.class(at))
            {
                self.of.parts.function(&format!("type:{class}"), function);
            }
            if words.at(at) != "@" || words.at(at + 1) != "Route" {
                continue;
            }
            let open = if words.at(at + 2) == "." {
                at + 4
            } else {
                at + 2
            };
            let given = words.arguments(open);
            let (method, path) = match words.at(at + 3) {
                name if open == at + 4 && VERBS.contains(&name) => {
                    (Some(verb(name)), given.first())
                }
                "mount" => continue,
                // `@Route('GET', '/x')`
                _ => (
                    given
                        .first()
                        .and_then(|it| self.of.text(it.start))
                        .map(str::to_owned),
                    given.get(1),
                ),
            };
            let (Some(method), Some(path)) = (method, path.and_then(|it| self.of.text(it.start)))
            else {
                continue;
            };
            let end = words.behind(open);
            let name = (end..(end + 30).min(words.count()))
                .find(|&at| words.is_word(at) && words.at(at + 1) == "(");
            let (Some(name), Some(class)) = (name, self.of.class(at)) else {
                continue;
            };
            let handler = Named {
                path: words.at(name).to_owned(),
                scope: Some(class),
                line: words.line(name),
            };
            let holder = format!("type:{class}");
            let made = Operation {
                handler: Some(handler),
                ..plain(&holder, &method, path)
            };
            self.of.register(made, None, at..name + 1);
        }
    }

    /// `class CancelCommand extends Command { final name = 'cancel'; void run() {} }`.
    fn commands(&mut self, args: bool) {
        let words = self.of.words;
        for at in 0..words.count() {
            // `CommandRunner('shop', '..')..addCommand(X())`, `final runner = CommandRunner(..)`
            if words.at(at) == "CommandRunner"
                && matches!(words.at(at + 1), "(" | "<")
                && words.before(at, 1) != "extends"
            {
                let open = (at + 1..(at + 8).min(words.count())).find(|&at| words.at(at) == "(");
                let Some(open) = open else { continue };
                let holder = self.of.nameless();
                self.of.parts.root(&holder);
                if let Some(name) = words
                    .arguments(open)
                    .first()
                    .and_then(|it| self.of.text(it.start))
                {
                    self.of.parts.own(&holder, name);
                }
                if words.before(at, 1) == "=" && words.is_word(at.saturating_sub(2)) {
                    self.of.declare(at - 2, &holder);
                }
                self.children(&holder, words.behind(open));
                continue;
            }
            if words.at(at + 1) == "."
                && let Some(holder) = self.of.router(at)
            {
                self.children(&holder, at + 1);
            }
            if words.at(at) == "class" && words.is_word(at + 1) {
                self.command(at, args);
            }
        }
    }

    /// `..addCommand(X())..addCommand(Y())`.
    fn children(&mut self, holder: &str, at: usize) {
        let words = self.of.words;
        let mut at = at;
        while matches!(words.at(at), "." | "..") {
            let name = at + 1 + usize::from(words.at(at + 1) == ".");
            if words.at(name + 1) != "(" {
                return;
            }
            if matches!(words.at(name), "addCommand" | "addSubcommand") {
                self.child(holder, name + 1);
            }
            at = words.behind(name + 1);
        }
    }

    fn child(&mut self, holder: &str, open: usize) {
        let given = self.of.words.arguments(open);
        if let Some(child) = given.first().filter(|it| self.of.words.is_word(it.start)) {
            let named = self.of.named(child.start);
            self.of.parts.mount_named(holder, "", &named);
        }
    }

    fn command(&mut self, at: usize, args: bool) {
        let words = self.of.words;
        let Some(open) = (at..(at + 40).min(words.count())).find(|&at| words.at(at) == "{") else {
            return;
        };
        let above = (at..open)
            .find(|&at| words.at(at) == "extends")
            .map(|at| words.at(at + 1));
        let runner = above == Some("CommandRunner");
        let Some(class) = self.of.class(open).filter(|_| {
            above.is_some_and(|name| {
                // A `Command` of the project is none of the command line.
                runner || name.ends_with("Command") && (args || name != "Command")
            })
        }) else {
            return;
        };
        let holder = format!("type:{class}");
        self.of.parts.names(&holder, class);
        if runner {
            self.of.parts.root(&holder);
        }
        let mut run = None;
        let mut stated = false;
        for at in open + 1..words.behind(open) {
            match words.at(at) {
                // `final name = 'cancel'`, `String get name => 'cancel'`
                "name" if !runner && !stated => {
                    let value = at
                        + 1
                        + usize::from(words.at(at + 1) == "=")
                        + usize::from(words.at(at + 2) == ">");
                    let value = value + usize::from(words.at(at + 1) == "=>");
                    if let Some(name) = self.of.text(value) {
                        self.of.parts.own(&holder, name);
                        stated = true;
                    }
                }
                "super" if runner && words.at(at + 1) == "(" => {
                    if let Some(name) = words
                        .arguments(at + 1)
                        .first()
                        .and_then(|it| self.of.text(it.start))
                    {
                        self.of.parts.own(&holder, name);
                    }
                }
                "addCommand" | "addSubcommand"
                    if words.at(at + 1) == "(" && words.before(at, 1) != "." =>
                {
                    self.child(&holder, at + 1);
                }
                name @ ("run" | "runCommand") if words.at(at + 1) == "(" && self.declares(at) => {
                    run = Some((at, name))
                }
                _ => {}
            }
        }
        // A base of the project states no name.
        if let Some((run, method)) = run.filter(|_| stated && !runner) {
            let handler = Named {
                path: method.to_owned(),
                scope: Some(class),
                line: words.line(run),
            };
            let made = Operation {
                handler: Some(handler),
                ..plain(&holder, "command", "")
            };
            self.of.register(made, None, at..at + 1);
        }
    }

    /// Whether a name with arguments is a declaration: `void run() {`, `Future<int> run() async`.
    fn declares(&self, at: usize) -> bool {
        let words = self.of.words;
        let typed = words.is_word(at.saturating_sub(1))
            && !matches!(words.before(at, 1), "return" | "await")
            || words.before(at, 1) == ">";
        typed && matches!(words.at(words.behind(at + 1)), "{" | "async" | "=" | "=>")
    }
}
