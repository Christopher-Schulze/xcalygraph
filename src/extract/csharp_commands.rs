//! Commands of System.CommandLine and jobs of Hangfire (`src/extract/registrations.rs`).

use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::paired::Paired;
use super::registrations::{Named, Operation};
use super::route_reader::{RouteReader, plain};
use crate::domain::facts::Facts;
use std::ops::Range;

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let commands = states("System.CommandLine") || states(": Command") || states("RootCommand");
    let jobs = states("RecurringJob");
    if !commands && !jobs {
        return;
    }
    let words = Paired::new(source, Lexer::new_cs(source.as_bytes()));
    let mut reader = Reader {
        of: RouteReader::new(&words, spans, facts),
    };
    if commands {
        reader.commands();
    }
    if jobs {
        reader.jobs();
    }
    reader.of.store();
}

struct Reader<'t, 'f> {
    of: RouteReader<'t, 'f>,
}

impl Reader<'_, '_> {
    fn commands(&mut self) {
        let words = self.of.words;
        // The class around that is a command, with the end of its body.
        let mut class: Option<(String, usize)> = None;
        for at in 0..words.count() {
            if class.as_ref().is_some_and(|(_, end)| at >= *end) {
                class = None;
            }
            // `class TaskCommand : Command { public TaskCommand() : base("task") { .. } }`
            if words.at(at) == "class"
                && words.at(at + 2) == ":"
                && matches!(words.at(at + 3), "Command" | "RootCommand")
            {
                let open = (at + 3..(at + 30).min(words.count())).find(|&at| words.at(at) == "{");
                if let Some(open) = open
                    && let Some(symbol) = self.of.class(open)
                {
                    let holder = format!("type:{symbol}");
                    self.of.parts.names(&holder, symbol);
                    if words.at(at + 3) == "RootCommand" {
                        self.of.parts.root(&holder);
                    }
                    class = Some((holder, words.behind(open)));
                }
                continue;
            }
            if words.at(at) == "base" && words.at(at + 1) == "(" && words.before(at, 1) == ":" {
                let name = words
                    .arguments(at + 1)
                    .first()
                    .and_then(|it| self.of.text(it.start));
                if let (Some((holder, _)), Some(name)) = (&class, name) {
                    self.of.parts.own(holder, name);
                }
                continue;
            }
            let bare = matches!(words.before(at, 1), ";" | "{" | "}")
                || words.before(at, 1) == "." && words.before(at, 2) == "this";
            if bare && let Some((holder, _)) = class.clone() {
                self.call(&holder, at);
            }
            if words.at(at + 1) == "."
                && let Some(holder) = self.of.router(at)
            {
                self.call(&holder, at + 2);
                continue;
            }
            // `var task = new Command("task", "..") { force, cancel }`
            let root = words.at(at + 1) == "RootCommand";
            if words.at(at) != "new" || !root && words.at(at + 1) != "Command" {
                continue;
            }
            let holder = self.of.nameless();
            let mut end = at + 2;
            if words.at(end) == "(" {
                // The text of a root is its description.
                let name = words
                    .arguments(end)
                    .first()
                    .and_then(|it| self.of.text(it.start));
                if let Some(name) = name.filter(|_| !root) {
                    self.of.parts.own(&holder, name);
                }
                end = words.behind(end);
            }
            if root {
                self.of.parts.root(&holder);
            }
            if words.at(end) == "{" {
                for child in words.arguments(end) {
                    self.child(&holder, child);
                }
            }
            if words.before(at, 1) == "=" && words.is_word(at.saturating_sub(2)) {
                self.of.declare(at - 2, &holder);
            } else if words.before(at, 1) == "return"
                && let Some(function) = self.of.function(at)
            {
                self.of.parts.function(&holder, function);
            }
        }
    }

    /// `Subcommands.Add(cancel)`, `SetAction(result => Cancel())` from its first word.
    fn call(&mut self, holder: &str, at: usize) {
        let words = self.of.words;
        let at = if words.at(at) == "Subcommands" && words.at(at + 1) == "." {
            at + 2
        } else {
            at
        };
        if words.at(at + 1) != "(" {
            return;
        }
        let given = words.arguments(at + 1);
        match (words.at(at), given.as_slice()) {
            ("Add" | "AddCommand", [child]) => self.child(holder, child.clone()),
            ("SetAction" | "SetHandler", [handler, ..]) => {
                let call = at..words.behind(at + 1);
                let code = self.is_code(handler);
                let named =
                    (!code && words.is_word(handler.start)).then(|| self.of.named(handler.start));
                let made = Operation {
                    handler: named,
                    ..plain(holder, "command", "")
                };
                self.of.register(made, code.then(|| handler.clone()), call);
            }
            _ => {}
        }
    }

    fn is_code(&self, given: &Range<usize>) -> bool {
        let words = self.of.words;
        given.clone().any(|at| {
            words.at(at) == "=>"
                || words.at(at) == "=" && words.at(at + 1) == ">"
                || words.at(at) == "delegate"
        })
    }

    fn child(&mut self, holder: &str, child: Range<usize>) {
        let words = self.of.words;
        if let Some(inner) = self.of.router(child.start).filter(|_| child.len() == 1) {
            self.of.parts.mount(holder, "", &inner);
        } else if words.at(child.start) == "new"
            && words.is_word(child.start + 1)
            && words.at(child.start + 1) != "Command"
        {
            let named = self.of.named(child.start + 1);
            self.of.parts.mount_named(holder, "", &named);
        }
    }

    /// `RecurringJob.AddOrUpdate<Mailer>("mail", mailer => mailer.Send(), Cron.Daily)`.
    fn jobs(&mut self) {
        let words = self.of.words;
        for at in 0..words.count() {
            if words.at(at) != "RecurringJob"
                || words.at(at + 1) != "."
                || words.at(at + 2) != "AddOrUpdate"
            {
                continue;
            }
            let Some(open) = (at + 3..(at + 12).min(words.count())).find(|&at| words.at(at) == "(")
            else {
                continue;
            };
            let given = words.arguments(open);
            let Some(job) = given.iter().position(|it| self.is_code(it)) else {
                continue;
            };
            let Some(when) = given.get(job + 1).filter(|it| !it.is_empty()) else {
                continue;
            };
            let when = match self.of.text(when.start) {
                Some(text) => text.to_owned(),
                None => when.clone().map(|at| words.at(at)).collect(),
            };
            let job = given[job].clone();
            let kind = (words.at(at + 3) == "<").then(|| words.at(open - 2));
            let method = (job.start..job.end).rev().find(|&at| {
                words.is_word(at) && words.at(at + 1) == "(" && words.before(at, 1) == "."
            });
            let handler = kind.zip(method).map(|(kind, method)| Named {
                path: format!("{kind}.{}", words.at(method)),
                ..self.of.named(method)
            });
            self.of.parts.root("jobs");
            let made = Operation {
                handler,
                ..plain("jobs", "schedule", &when)
            };
            self.of.register(made, Some(job), at..words.behind(open));
        }
    }
}
