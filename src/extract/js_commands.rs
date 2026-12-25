//! Commands and jobs that scripts register: commander, yargs; BullMQ and node-cron
//! (`src/extract/registrations.rs`).

use super::engine::Spans;
use super::paired::Paired;
use super::registrations::{Named, Operation};
use super::route_reader::{RouteReader, plain};
use crate::domain::facts::Facts;
use crate::domain::hash::FastMap;
use std::ops::Range;

pub(super) fn add<'t>(
    source: &'t str,
    lexed: &dyn Fn() -> &'t Paired<'t>,
    spans: &Spans,
    facts: &mut Facts,
) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let (commander, yargs) = (states("commander"), states("yargs"));
    let module = states("export const handler") && states("export const command")
        || states("exports.handler") && states("exports.command");
    let jobs = states("bullmq") || states("node-cron");
    if !(commander || yargs || module || jobs) {
        return;
    }
    let mut reader = Reader {
        of: RouteReader::new(lexed(), spans, facts),
    };
    if commander {
        reader.commander();
    }
    if yargs {
        reader.yargs();
    }
    if module {
        reader.module();
    }
    if jobs {
        reader.jobs();
    }
    reader.of.store();
}

struct Reader<'t, 'f> {
    of: RouteReader<'t, 'f>,
}

impl<'t> Reader<'t, '_> {
    fn is_code(&self, given: &Range<usize>) -> bool {
        given.clone().any(|at| {
            matches!(self.of.words.at(at), "function" | "=>")
                || self.of.words.at(at) == "=" && self.of.words.at(at + 1) == ">"
        })
    }

    fn operation(&mut self, made: Operation<'_>, handler: &Range<usize>, call: Range<usize>) {
        // `action(wrap(run))`
        let words = self.of.words;
        let open = self.of.name_end(handler.start) + 1;
        let inner = match words.at(open) == "(" && words.is_word(handler.start) {
            true => words.arguments(open),
            false => Vec::new(),
        };
        let handler = match inner.as_slice() {
            [only] if words.is_word(only.start) => only,
            _ => handler,
        };
        let code = self.is_code(handler);
        let named = !code && self.of.words.is_word(handler.start);
        let handler_name = named.then(|| self.of.named(handler.start));
        let made = Operation {
            handler: handler_name,
            ..made
        };
        self.of.register(made, code.then(|| handler.clone()), call);
    }

    /// `const task = program.command('task')`, `new Command('report').action(print)`.
    fn commander(&mut self) {
        let mut at = 0;
        while at < self.of.words.count() {
            if self.of.words.at(at) == "return"
                && self.of.words.at(at + 2) != "."
                && let (Some(holder), Some(function)) =
                    (self.of.router(at + 1), self.of.function(at))
            {
                self.of.parts.function(&holder, function);
            }
            let made = self.of.words.at(at) == "new"
                && self.of.words.at(at + 1) == "Command"
                && self.of.words.at(at + 2) == "(";
            let (holder, next) = if made {
                let holder = self.of.nameless();
                let name = self
                    .of
                    .words
                    .arguments(at + 2)
                    .first()
                    .and_then(|it| self.of.text(it.start));
                if let Some(name) = name {
                    self.of.parts.own(&holder, name);
                }
                (holder, self.of.words.behind(at + 2))
            } else if let Some(holder) = self
                .of
                .router(at)
                .filter(|_| self.of.words.at(at + 1) == ".")
            {
                (holder, at + 1)
            } else if self.of.words.at(at) == "program"
                && self.of.words.at(at + 1) == "."
                && self.of.words.before(at, 1) != "."
            {
                // `import { program } from 'commander'`
                ("program".to_owned(), at + 1)
            } else {
                at += 1;
                continue;
            };
            let (end_holder, end) = self.command(holder, next, at);
            let before = self.of.words.before(at, 1);
            if before == "=" && self.of.words.is_word(at - 2) {
                self.of.declare(at - 2, &end_holder);
            } else if before == "return"
                && let Some(function) = self.of.function(at)
            {
                self.of.parts.function(&end_holder, function);
            }
            at = end.max(at + 1);
        }
    }

    /// The calls on a command; `.command('x')` goes on with the new one.
    fn command(&mut self, holder: String, at: usize, start: usize) -> (String, usize) {
        let mut holder = holder;
        let mut at = at;
        let mut start = start;
        let mut note = String::new();
        while self.of.words.at(at) == "." && self.of.words.at(at + 2) == "(" {
            let method = self.of.words.at(at + 1);
            let open = at + 2;
            let end = self.of.words.behind(open);
            let given = self.of.words.arguments(open);
            let first = given.first().and_then(|it| self.of.text(it.start));
            match method {
                "name" => {
                    if let Some(name) = first {
                        self.of.parts.own(&holder, name);
                    }
                }
                // With a description it is a program of its own.
                "command"
                    if given.len() == 1
                        || given
                            .get(1)
                            .is_some_and(|it| self.of.words.at(it.start) == "{") =>
                {
                    let Some(name) = first.and_then(|text| text.split_whitespace().next()) else {
                        return (holder, end);
                    };
                    let inner = self.of.nameless();
                    self.of.parts.mount(&holder, name, &inner);
                    holder = inner;
                    start = at + 1;
                    note.clear();
                }
                "alias" => {
                    if let Some(alias) = first {
                        note = format!("alias {alias}");
                    }
                }
                "action" => {
                    if let Some(handler) = given.first() {
                        let made = Operation {
                            note: note.clone(),
                            ..plain(&holder, "command", "")
                        };
                        self.operation(made, handler, start..end);
                    }
                }
                "addCommand" => {
                    if let Some(child) = given.first() {
                        match self.of.router(child.start) {
                            _ if self.of.words.at(child.start) == "new"
                                && self.of.words.at(child.start + 1) == "Command" =>
                            {
                                let inner = self.of.nameless();
                                let open = child.start + 2;
                                let name = self
                                    .of
                                    .words
                                    .arguments(open)
                                    .first()
                                    .and_then(|it| self.of.text(it.start));
                                if let Some(name) = name {
                                    self.of.parts.own(&inner, name);
                                }
                                self.of.parts.mount(&holder, "", &inner);
                                self.command(inner, self.of.words.behind(open), child.start);
                            }
                            Some(inner) if child.len() == 1 => {
                                self.of.parts.mount(&holder, "", &inner)
                            }
                            _ if self.of.words.is_word(child.start)
                                && self.of.words.at(child.start) != "new" =>
                            {
                                let named = self.of.named(child.start);
                                self.of.parts.mount_named(&holder, "", &named);
                            }
                            _ => {}
                        }
                    }
                }
                // `postAction` runs behind the command.
                "hook" if first.is_some_and(|name| name.starts_with("pre")) => {
                    if let Some(guard) = given
                        .get(1)
                        .filter(|it| self.of.words.is_word(it.start) && !self.is_code(it))
                    {
                        let named = self.of.named(guard.start);
                        self.of.parts.guard_all(&holder, &named);
                    }
                }
                "parse" | "parseAsync" => self.of.parts.root(&holder),
                _ => {}
            }
            at = end;
        }
        (holder, at)
    }

    /// `yargs(argv).command('task', 'tasks', (y) => y.command('cancel <id>', .., cancel))`.
    fn yargs(&mut self) {
        let mut at = 0;
        while at < self.of.words.count() {
            if self.of.words.at(at) != "yargs"
                || self.of.words.before(at, 1) == "."
                || !matches!(self.of.words.at(at + 1), "(" | ".")
            {
                at += 1;
                continue;
            }
            let next = if self.of.words.at(at + 1) == "(" {
                self.of.words.behind(at + 1)
            } else {
                at + 1
            };
            self.of.parts.root("yargs");
            let end = self.tree("yargs", next, 0);
            at = end.max(at + 1);
        }
    }

    fn tree(&mut self, holder: &str, at: usize, depth: usize) -> usize {
        let mut at = at;
        while self.of.words.at(at) == "." && self.of.words.at(at + 2) == "(" {
            let open = at + 2;
            let end = self.of.words.behind(open);
            let given = self.of.words.arguments(open);
            match (self.of.words.at(at + 1), given.as_slice()) {
                ("scriptName", [name, ..]) => {
                    if let Some(name) = self.of.text(name.start) {
                        self.of.parts.own(holder, name);
                    }
                }
                // A module with `command` and `handler`.
                ("command", [module]) if self.of.words.is_word(module.start) => {
                    let named = self.of.named(module.start);
                    self.of.parts.mount_named(holder, "", &named);
                }
                // `.command({ command: 'serve [port]', handler: serve })`
                ("command", [module]) if self.of.words.at(module.start) == "{" => {
                    let fields = self.of.words.arguments(module.start);
                    let field = |name: &str| {
                        let own = fields
                            .iter()
                            .find(|it| self.of.words.at(it.start) == name)?;
                        let value =
                            own.start + 2 * usize::from(self.of.words.at(own.start + 1) == ":");
                        Some(value..own.end)
                    };
                    let name = field("command").and_then(|it| self.of.text(it.start));
                    let name = name.and_then(|text| text.split_whitespace().next());
                    if let (Some(name), Some(handler)) = (name, field("handler")) {
                        let name = if name == "$0" { "" } else { name };
                        self.operation(plain(holder, "command", name), &handler, at + 1..end);
                    }
                }
                ("command", [name, rest @ ..]) if !rest.is_empty() => {
                    let first = if self.of.words.at(name.start) == "[" {
                        name.start + 1
                    } else {
                        name.start
                    };
                    let Some(name) = self
                        .of
                        .text(first)
                        .and_then(|text| text.split_whitespace().next())
                    else {
                        at = end;
                        continue;
                    };
                    let name = if name == "$0" { "" } else { name };
                    // Commands of the builder hang below this one.
                    let builder = rest.get(1).filter(|it| self.is_code(it)).cloned();
                    let nested = builder.and_then(|it| {
                        it.clone().find(|&at| {
                            self.of.words.at(at) == "." && self.of.words.at(at + 1) == "command"
                        })
                    });
                    if let Some(nested) = nested.filter(|_| depth < 12) {
                        let inner = self.of.nameless();
                        self.of.parts.mount(holder, name, &inner);
                        self.tree(&inner, nested, depth + 1);
                    }
                    if let Some(handler) = rest.get(2) {
                        self.operation(plain(holder, "command", name), handler, at + 1..end);
                    }
                }
                ("middleware", [guard, ..])
                    if self.of.words.is_word(guard.start) && !self.is_code(guard) =>
                {
                    let named = self.of.named(guard.start);
                    self.of.parts.guard_all(holder, &named);
                }
                _ => {}
            }
            at = end;
        }
        at
    }

    /// `export const command = 'serve [port]'; export const handler = ..`.
    fn module(&mut self) {
        let value = |name: &str| {
            (0..self.of.words.count())
                .find(|&at| self.of.words.at(at) == name && self.of.words.at(at + 1) == "=")
                .map(|at| at + 2)
        };
        let (Some(command), Some(handler)) = (value("command"), value("handler")) else {
            return;
        };
        let Some(name) = self
            .of
            .text(command)
            .and_then(|text| text.split_whitespace().next())
        else {
            return;
        };
        let named = Named {
            path: "handler".to_owned(),
            scope: None,
            line: self.of.words.line(handler),
        };
        let made = Operation {
            handler: Some(named),
            ..plain("module", "command", name)
        };
        self.of.register(made, None, command..command + 1);
        // `commandDir('cmds')` and lists of modules hang it in without naming it.
        self.of.parts.either("module");
        self.of.parts.export("module", "default");
    }

    /// `new Worker('mail', send)`, `new Queue('mail').add(..)`, `cron.schedule('0 3 * * *', f)`.
    fn jobs(&mut self) {
        let mut queues: FastMap<&'t str, &'t str> = FastMap::default();
        // `worker_threads` has a `Worker`, too.
        let from_bullmq = self.of.facts.imports.iter().any(|import| {
            &*import.spec == "bullmq" && import.names.iter().any(|name| **name == *"Worker")
        });
        for at in 0..self.of.words.count() {
            if self.of.words.at(at) == "new"
                && matches!(self.of.words.at(at + 1), "Worker" | "Queue")
                && self.of.words.at(at + 2) == "("
            {
                let given = self.of.words.arguments(at + 2);
                let Some(queue) = given.first().and_then(|it| self.of.text(it.start)) else {
                    continue;
                };
                if self.of.words.at(at + 1) == "Queue" {
                    if self.of.words.before(at, 1) == "=" {
                        queues.insert(self.of.words.at(at - 2), queue);
                    }
                } else if let Some(handler) = given.get(1).filter(|_| from_bullmq) {
                    self.of.parts.root("jobs");
                    let call = at..self.of.words.behind(at + 2);
                    self.operation(plain("jobs", "job", queue), handler, call);
                }
            }
            if self.of.words.at(at) == "cron"
                && self.of.words.at(at + 1) == "."
                && self.of.words.at(at + 2) == "schedule"
                && self.of.words.at(at + 3) == "("
            {
                let given = self.of.words.arguments(at + 3);
                if let (Some(when), Some(handler)) = (
                    given.first().and_then(|it| self.of.text(it.start)),
                    given.get(1),
                ) {
                    self.of.parts.root("schedule");
                    let call = at..self.of.words.behind(at + 3);
                    self.operation(plain("schedule", "schedule", when), handler, call);
                }
            }
            if self.of.words.at(at + 1) == "."
                && matches!(self.of.words.at(at + 2), "add" | "addBulk")
                && self.of.words.at(at + 3) == "("
                && let Some(queue) = queues.get(self.of.words.at(at))
            {
                let scope = self.of.scopes.at(self.of.words.start(at));
                self.of
                    .parts
                    .raise(&format!("job {queue}"), scope, self.of.words.line(at));
            }
        }
    }
}
