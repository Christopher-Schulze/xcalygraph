//! What Python programs register: addresses with Flask, FastAPI and Django, commands with click,
//! typer, argparse and `manage.py`, jobs with Celery and APScheduler
//! (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok};
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts};
use crate::domain::facts::{Facts, SymKind};
use crate::domain::hash::FastMap;
use std::ops::Range;

const METHODS: [&str; 8] = [
    "get",
    "post",
    "put",
    "patch",
    "delete",
    "head",
    "options",
    "websocket",
];
/// Words of the frameworks, one of which stands in each file that registers something.
const SIGNALS: [&str; 12] = [
    "flask",
    "Flask",
    "fastapi",
    "starlette",
    "django",
    "rest_framework",
    "click",
    "typer",
    "argparse",
    "celery",
    "apscheduler",
    "Blueprint",
];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Flask,
    FastApi,
    Rest,
    Click,
    Typer,
    Parser,
    Scheduler,
    Celery,
}

pub(super) fn add(path: &str, source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    if !SIGNALS.iter().any(|word| states(word)) {
        return;
    }
    let mut reader = Reader {
        words: Paired::new(source, Lexer::new_py(source.as_bytes())),
        scopes: Scopes::new(spans),
        routers: FastMap::default(),
        parts: Parts::default(),
        facts,
        made: 0,
        module: module(path),
        typer: Vec::new(),
    };
    if let Some(name) = path
        .rsplit_once("/management/commands/")
        .and_then(|(_, name)| name.strip_suffix(".py"))
        .filter(|name| !name.starts_with('_'))
    {
        reader.managed(name);
    }
    let mut at = 0;
    while at < reader.words.count() {
        at = reader.read(at).max(at + 1);
    }
    reader.single_commands();
    reader.parts.keep_slash();
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

/// `shop.tasks` of `src/shop/tasks.py`.
fn module(path: &str) -> String {
    let path = path.strip_suffix(".py").unwrap_or(path);
    let path = path.strip_prefix("src/").unwrap_or(path);
    path.strip_suffix("/__init__")
        .unwrap_or(path)
        .replace('/', ".")
}

struct Reader<'t, 'f> {
    words: Paired<'t>,
    scopes: Scopes<'f>,
    routers: FastMap<(Option<u32>, String), (String, Kind)>,
    parts: Parts,
    facts: &'f mut Facts,
    made: usize,
    module: String,
    /// Commands of typer with their application.
    typer: Vec<(String, u32)>,
}

/// An argument with its name.
struct Given<'t> {
    name: &'t str,
    value: Range<usize>,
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

    fn path(&self, at: usize) -> (String, usize) {
        let mut end = at;
        while self.words.at(end + 1) == "." && self.words.is_word(end + 2) {
            end += 2;
        }
        ((at..=end).map(|at| self.words.at(at)).collect(), end + 1)
    }

    fn named(&self, at: usize) -> Named {
        Named {
            path: self.path(at).0,
            scope: self.function(at),
            line: self.words.line(at),
        }
    }

    /// The text of a literal; `r"^tags/$"`, too.
    fn text(&self, given: &Range<usize>) -> Option<&'t str> {
        let token = self
            .words
            .tokens
            .get(given.start)
            .filter(|_| given.len() == 1)?;
        if !matches!(token.kind, Tok::Str | Tok::RawStr | Tok::Rune) {
            return None;
        }
        let whole = self.words.at(given.start);
        let text = whole.trim_start_matches(|ch: char| ch.is_ascii_alphabetic());
        let quote = text.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
        let inner = text.trim_matches(quote);
        let filled = whole.starts_with(['f', 'F']) && inner.contains('{');
        (!filled).then_some(inner)
    }

    /// The text of a prefix; one that the program computes as `{settings.prefix}`.
    fn prefix(&self, given: &Range<usize>) -> String {
        self.text(given).map_or_else(
            || {
                let written: String = given.clone().map(|at| self.words.at(at)).collect();
                format!("{{{written}}}")
            },
            str::to_owned,
        )
    }

    fn given(&self, open: usize) -> Vec<Given<'t>> {
        let list = self.words.arguments(open);
        list.into_iter()
            .map(|value| {
                let named =
                    self.words.is_word(value.start) && self.words.at(value.start + 1) == "=";
                Given {
                    name: if named {
                        self.words.at(value.start)
                    } else {
                        ""
                    },
                    value: if named {
                        value.start + 2..value.end
                    } else {
                        value
                    },
                }
            })
            .collect()
    }

    /// The router that a word means, and the token behind its name.
    fn router(&self, at: usize) -> Option<(String, Kind, usize)> {
        if !self.words.is_word(at) || self.words.before(at, 1) == "." {
            return None;
        }
        let mut name = self.words.at(at).to_owned();
        let mut behind = at + 1;
        if name == "self" && self.words.at(at + 1) == "." && self.words.is_word(at + 2) {
            name = format!("self.{}", self.words.at(at + 2));
            behind = at + 3;
        }
        [self.function(at), None].into_iter().find_map(|scope| {
            let (holder, kind) = self.routers.get(&(scope, name.clone()))?;
            Some((holder.clone(), *kind, behind))
        })
    }

    /// `app()` with one command and no callback runs that command without its name.
    fn single_commands(&mut self) {
        for at in 0..self.words.count() {
            let Some((holder, Kind::Typer, behind)) = self.router(at) else {
                continue;
            };
            let own: Vec<u32> = self
                .typer
                .iter()
                .filter(|(it, _)| *it == holder)
                .map(|(_, symbol)| *symbol)
                .collect();
            if self.words.at(behind) == "("
                && let &[command] = own.as_slice()
                && command != u32::MAX
            {
                self.facts.symbols[command as usize].name = "command ".into();
            }
        }
    }

    /// Reads what starts at a token; returns the token to go on with.
    fn read(&mut self, at: usize) -> usize {
        match self.words.at(at) {
            "@" if self.words.is_word(at + 1) => return self.decorated(at),
            "=" => self.assigned(at),
            "urlpatterns" => return self.patterns(at),
            _ => {}
        }
        self.parameter(at);
        self.handed(at);
        if let Some((holder, kind, behind)) = self.router(at)
            && self.words.at(behind) == "."
            && self.words.at(behind + 2) == "("
        {
            self.call(&holder, kind, self.words.at(behind + 1), behind + 2, at);
        }
        at + 1
    }

    /// `def register(app): app.register_blueprint(..)`: what a caller hands over.
    fn parameter(&mut self, at: usize) {
        if self.words.at(at + 1) != "." || self.words.at(at + 3) != "(" || self.router(at).is_some()
        {
            return;
        }
        let kind = match self.words.at(at + 2) {
            "register_blueprint" | "add_url_rule" | "before_request" => Kind::Flask,
            "include_router" | "add_middleware" => Kind::FastApi,
            "add_typer" => Kind::Typer,
            "add_command" => Kind::Click,
            "add_parser" => Kind::Parser,
            _ => return,
        };
        let word = self.words.at(at);
        let Some(function) = self.function(at).filter(|_| self.words.is_word(at)) else {
            return;
        };
        let signature = self.facts.symbols[function as usize].signature.as_str();
        let list = signature.split_once('(').map_or("", |(_, list)| list);
        let stated = list
            .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .any(|name| name == word);
        if stated {
            let holder = format!("{function}:{word}");
            self.routers
                .insert((Some(function), word.to_owned()), (holder.clone(), kind));
            self.parts.function(&holder, function);
        }
    }

    /// `register_blueprints(app)`: the function registers with the router that it gets.
    fn handed(&mut self, at: usize) {
        if !self.words.is_word(at) || matches!(self.words.before(at, 1), "." | "def" | "class") {
            return;
        }
        let (_, open) = self.path(at);
        if self.words.at(open) != "(" {
            return;
        }
        let first = self.words.arguments(open).into_iter().next();
        // `build(parser.add_subparsers())`
        let tree = |given: &Range<usize>| self.words.at(given.start + 2) == "add_subparsers";
        let Some(first) = first.filter(|given| given.len() == 1 || tree(given)) else {
            return;
        };
        if let Some((holder, ..)) = self.router(first.start) {
            let named = self.named(at);
            self.parts.mount_named(&holder, "", &named);
        }
    }

    /// `app = Flask(__name__)`, `router = APIRouter(prefix="/x")`, `run = commands.add_parser("run")`.
    fn assigned(&mut self, at: usize) {
        let name = at.saturating_sub(1);
        if !self.words.is_word(name) || !self.words.is_word(at + 1) {
            return;
        }
        let field = self.words.before(name, 1) == "." && self.words.before(name, 2) == "self";
        if self.words.before(name, 1) == "." && !field {
            return;
        }
        let (path, open) = self.path(at + 1);
        if self.words.at(open) != "(" {
            return;
        }
        let word = self.words.at(name);
        let scope = self.function(at).filter(|_| !field);
        let key = if field {
            format!("self.{word}")
        } else {
            word.to_owned()
        };
        let holder = scope.map_or_else(|| key.clone(), |scope| format!("{scope}:{key}"));
        let given = self.given(open);
        let of = |name: &str| {
            given
                .iter()
                .find(|it| it.name == name)
                .map(|it| it.value.clone())
        };
        let last = path.rsplit('.').next().unwrap_or(&path);
        let kind = match last {
            "Flask" | "Quart" => Kind::Flask,
            "FastAPI" | "Starlette" => Kind::FastApi,
            "Blueprint" => Kind::Flask,
            "APIRouter" => Kind::FastApi,
            "DefaultRouter" | "SimpleRouter" => Kind::Rest,
            "Typer" => Kind::Typer,
            "ArgumentParser" => Kind::Parser,
            "Celery" => Kind::Celery,
            _ if last.ends_with("Scheduler") => Kind::Scheduler,
            "add_subparsers" | "add_parser" | "add_argument_group" => {
                // The same tree goes on under another name.
                self.parameter(at + 1);
                let Some((parent, Kind::Parser, _)) = self.router(at + 1) else {
                    return;
                };
                let child = match last {
                    "add_parser" => self.parser(&parent, open),
                    _ => parent,
                };
                self.routers.insert((scope, key), (child, Kind::Parser));
                return;
            }
            _ => return,
        };
        match last {
            "Flask" | "Quart" | "FastAPI" | "Starlette" | "Celery" | "ArgumentParser" => {
                self.parts.root(&holder)
            }
            "Typer" => self.parts.either(&holder),
            _ if kind == Kind::Scheduler => self.parts.root(&holder),
            _ => {}
        }
        if let Some(program) = of("prog").and_then(|it| self.text(&it)) {
            self.parts.own(&holder, program);
        }
        if let Some(prefix) = of("prefix").or_else(|| of("url_prefix")) {
            let prefix = self.prefix(&prefix);
            self.parts.own(&holder, &prefix);
        }
        if let Some(guards) = of("dependencies") {
            self.dependencies(&holder, guards);
        }
        self.routers.insert((scope, key), (holder.clone(), kind));
        // `def create_app(): app = Flask(..); return app`
        if let Some(function) = scope {
            self.parts.function(&holder, function);
        }
    }

    /// `commands.add_parser("cancel", aliases=["stop"])`: a command below `parent`.
    fn parser(&mut self, parent: &str, open: usize) -> String {
        let inner = self.nameless();
        let given = self.given(open);
        if let Some(name) = given.first().and_then(|it| self.text(&it.value)) {
            self.parts.mount(parent, name, &inner);
        }
        inner
    }

    /// `[Depends(user), Depends(owner)]`.
    fn dependencies(&mut self, holder: &str, given: Range<usize>) {
        for named in self.depends(given) {
            self.parts.guard_all(holder, &named);
        }
    }

    fn depends(&self, given: Range<usize>) -> Vec<Named> {
        given
            .clone()
            .filter(|&at| {
                matches!(self.words.at(at), "Depends" | "Security") && self.words.at(at + 1) == "("
            })
            .filter(|&at| self.words.is_word(at + 2))
            .map(|at| self.named(at + 2))
            .collect()
    }

    /// A call on a router outside of a decorator.
    fn call(&mut self, holder: &str, kind: Kind, method: &str, open: usize, at: usize) {
        let given = self.given(open);
        let of = |name: &str| {
            given
                .iter()
                .find(|it| it.name == name)
                .map(|it| it.value.clone())
        };
        let first = given
            .first()
            .filter(|it| it.name.is_empty())
            .map(|it| it.value.clone());
        let end = self.words.behind(open);
        let lines = self.words.line(at)..self.words.line(end - 1);
        match (kind, method) {
            (Kind::Flask, "register_blueprint") | (Kind::FastApi, "include_router") => {
                let Some(child) = first else { return };
                let prefix = of("url_prefix").or_else(|| of("prefix"));
                let mut above = holder.to_owned();
                if let Some(guards) = of("dependencies") {
                    above = self.nameless();
                    self.parts.mount(holder, "", &above);
                    self.dependencies(&above, guards);
                }
                let mut prefix = prefix.map_or(String::new(), |it| self.prefix(&it));
                // Flask: the prefix of the registration replaces the one of the blueprint.
                if kind == Kind::Flask && !prefix.is_empty() {
                    prefix.insert(0, '!');
                }
                match self.router(child.start) {
                    Some((inner, _, behind)) if behind >= child.end => {
                        self.parts.mount(&above, &prefix, &inner)
                    }
                    _ => {
                        let named = self.named(child.start);
                        self.parts.mount_named(&above, &prefix, &named);
                    }
                }
            }
            (Kind::FastApi, "add_middleware") => {
                if let Some(named) = first.map(|it| self.named(it.start)) {
                    self.parts.guard_all(holder, &named);
                }
            }
            // `app.mount("/subapi", subapi)`
            (Kind::FastApi, "mount") => {
                let child = of("app").or_else(|| given.get(1).map(|it| it.value.clone()));
                if let (Some(path), Some(child)) = (first, child)
                    && self.words.is_word(child.start)
                {
                    let prefix = self.prefix(&path);
                    match self.router(child.start) {
                        Some((inner, ..)) => self.parts.mount(holder, &prefix, &inner),
                        None => {
                            let named = self.named(child.start);
                            self.parts.mount_named(holder, &prefix, &named);
                        }
                    }
                }
            }
            (Kind::Flask, "add_url_rule") | (Kind::FastApi, "add_api_route") => {
                let place = if kind == Kind::Flask { 2 } else { 1 };
                let handler = of("view_func").or_else(|| of("endpoint"));
                let handler = handler.or_else(|| given.get(place).map(|it| it.value.clone()));
                if let (Some(path), Some(handler)) = (first.and_then(|it| self.text(&it)), handler)
                {
                    // A class answers with its methods.
                    let class = self.path(handler.start).0.ends_with(".as_view");
                    for verb in self.verbs(of("methods"), if class { "ANY" } else { "GET" }) {
                        self.operation(
                            holder,
                            &verb,
                            path,
                            Some(self.view(&handler)),
                            Vec::new(),
                            lines.clone(),
                        );
                    }
                }
            }
            (Kind::Rest, "register") => {
                let class = of("viewset").or_else(|| given.get(1).map(|it| it.value.clone()));
                if let (Some(path), Some(class)) = (first.and_then(|it| self.text(&it)), class) {
                    let path = format!("{path}/");
                    self.operation(
                        holder,
                        "REST",
                        &path,
                        Some(self.view(&class)),
                        Vec::new(),
                        lines,
                    );
                }
            }
            (Kind::Click, "add_command") => {
                if let Some(child) = first {
                    let named = self.named(child.start);
                    // Another name replaces that of the command.
                    let name = of("name").or_else(|| given.get(1).map(|it| it.value.clone()));
                    let name = name.and_then(|it| self.text(&it));
                    let name = name.map_or(String::new(), |name| format!("!{name}"));
                    match self.router(child.start) {
                        Some((inner, ..)) => self.parts.mount(holder, &name, &inner),
                        None => self.parts.mount_named(holder, &name, &named),
                    }
                }
            }
            (Kind::Typer, "add_typer") => {
                let name = of("name").and_then(|it| self.text(&it)).unwrap_or("");
                if let Some(child) = first {
                    match self.router(child.start) {
                        Some((inner, _, behind)) if behind >= child.end => {
                            self.parts.mount(holder, name, &inner)
                        }
                        _ => {
                            let named = self.named(child.start);
                            self.parts.mount_named(holder, name, &named);
                        }
                    }
                }
            }
            (Kind::Parser, "set_defaults") => {
                let run = ["func", "handler", "command", "cmd", "run"]
                    .iter()
                    .find_map(|name| of(name));
                let value = |at: usize| matches!(self.words.at(at), "True" | "False" | "None");
                if let Some(run) =
                    run.filter(|run| self.words.is_word(run.start) && !value(run.start))
                {
                    self.operation(
                        holder,
                        "command",
                        "",
                        Some(self.named(run.start)),
                        Vec::new(),
                        lines,
                    );
                }
            }
            (Kind::Scheduler, "add_job") => {
                if let Some(run) = first.filter(|run| self.words.is_word(run.start)) {
                    let when = self.when(&given[1..]);
                    self.operation(
                        holder,
                        "schedule",
                        &when,
                        Some(self.named(run.start)),
                        Vec::new(),
                        lines,
                    );
                }
            }
            _ => {}
        }
    }

    /// `interval minutes=5`.
    fn when(&self, given: &[Given<'t>]) -> String {
        let parts: Vec<String> = given
            .iter()
            .map(|it| {
                let value = self.prefix(&it.value);
                let value = value.trim_matches(['{', '}']);
                if it.name.is_empty() {
                    value.to_owned()
                } else {
                    format!("{}={value}", it.name)
                }
            })
            .collect();
        parts.join(" ")
    }

    /// `views.show`, `Feed.as_view()`: the function or the class that answers.
    fn view(&self, given: &Range<usize>) -> Named {
        let mut named = self.named(given.start);
        if let Some(class) = named.path.strip_suffix(".as_view") {
            named.path = class.to_owned();
        }
        // `login_required(view)`, `csrf_exempt(Feed.as_view())`
        let open = self.path(given.start).1;
        if self.words.at(open) == "(" && !self.path(given.start).0.ends_with(".as_view") {
            let inner = self.words.arguments(open).into_iter().next();
            if let Some(inner) = inner.filter(|it| self.words.is_word(it.start)) {
                return self.view(&inner);
            }
        }
        named
    }

    fn verbs(&self, given: Option<Range<usize>>, standard: &str) -> Vec<String> {
        let stated = given.map_or(Vec::new(), |list| {
            list.clone()
                .filter_map(|at| self.text(&(at..at + 1)))
                .map(str::to_ascii_uppercase)
                .collect()
        });
        if stated.is_empty() {
            vec![standard.to_owned()]
        } else {
            stated
        }
    }

    fn operation(
        &mut self,
        holder: &str,
        kind: &str,
        path: &str,
        handler: Option<Named>,
        guards: Vec<Named>,
        lines: Range<u32>,
    ) -> u32 {
        self.parts.operation(
            self.facts,
            Operation {
                kind,
                path,
                holder,
                handler,
                guards,
                note: String::new(),
                lines,
            },
        )
    }

    /// Decorators and the function below them: `@bp.route("/x")`, `@task.command("cancel")`.
    fn decorated(&mut self, at: usize) -> usize {
        // Each with its first token, its path and its bracket.
        let mut found: Vec<(usize, String, Option<usize>)> = Vec::new();
        let mut next = at;
        while self.words.at(next) == "@" && self.words.is_word(next + 1) {
            let (path, open) = self.path(next + 1);
            let called =
                self.words.at(open) == "(" && self.words.line(open) == self.words.line(open - 1);
            found.push((next + 1, path, called.then_some(open)));
            next = if called {
                self.words.behind(open)
            } else {
                open
            };
        }
        let start = next + usize::from(self.words.at(next) == "async");
        if self.words.at(start) != "def" || !self.words.is_word(start + 1) {
            return next;
        }
        let function = self.words.at(start + 1);
        let handler = Named {
            path: function.to_owned(),
            scope: None,
            line: self.words.line(start),
        };
        let parameters = start + 2..self.words.behind(start + 2);
        for place in 0..found.len() {
            let (first, path, open) = found[place].clone();
            let given = open.map_or(Vec::new(), |open| self.given(open));
            let of = |name: &str| {
                given
                    .iter()
                    .find(|it| it.name == name)
                    .map(|it| it.value.clone())
            };
            let text = given
                .first()
                .filter(|it| it.name.is_empty())
                .and_then(|it| self.text(&it.value));
            let lines = self.words.line(first)..self.words.line(start);
            let method = path.rsplit('.').next().unwrap_or(&path);
            // What stands below the registration wraps the function that is registered.
            let below = || -> Vec<Named> {
                found[place + 1..]
                    .iter()
                    .map(|(at, ..)| self.named(*at))
                    .collect()
            };
            let stated = of("name").and_then(|it| self.text(&it));
            let known = self
                .router(first)
                .filter(|(_, _, behind)| self.words.at(*behind) == ".")
                .or_else(|| self.imported(first, &path, method, text));
            let Some((holder, kind, _)) = known else {
                self.alone(&path, &given, &handler, function, lines);
                continue;
            };
            match (kind, method) {
                (Kind::Flask | Kind::FastApi, "route" | "api_route") => {
                    let mut guards = below();
                    guards.extend(self.depends(parameters.clone()));
                    let path = text.or_else(|| of("path").and_then(|it| self.text(&it)));
                    for verb in self.verbs(of("methods"), "GET") {
                        self.operation(
                            &holder,
                            &verb,
                            path.unwrap_or(""),
                            Some(handler.clone()),
                            guards.clone(),
                            lines.clone(),
                        );
                    }
                }
                (Kind::Flask | Kind::FastApi, verb) if METHODS.contains(&verb) => {
                    let mut guards = of("dependencies").map_or(Vec::new(), |it| self.depends(it));
                    guards.extend(below());
                    guards.extend(self.depends(parameters.clone()));
                    let path = text.or_else(|| of("path").and_then(|it| self.text(&it)));
                    let verb = if verb == "websocket" {
                        "WS".to_owned()
                    } else {
                        verb.to_ascii_uppercase()
                    };
                    self.operation(
                        &holder,
                        &verb,
                        path.unwrap_or(""),
                        Some(handler.clone()),
                        guards,
                        lines,
                    );
                }
                (Kind::Flask, "before_request" | "before_app_request")
                | (Kind::FastApi, "middleware")
                | (Kind::Typer, "callback") => {
                    self.parts.guard_all(&holder, &handler);
                    // With a callback the application is a group.
                    self.typer.push((holder, u32::MAX));
                }
                (Kind::Click | Kind::Typer, "command")
                | (Kind::Flask, "cli.command" | "command") => {
                    let name = text.or(stated);
                    let name = name.map_or_else(|| command_name(function, kind), str::to_owned);
                    let symbol = self.operation(
                        &holder,
                        "command",
                        &name,
                        Some(handler.clone()),
                        Vec::new(),
                        lines,
                    );
                    self.typer.push((holder, symbol));
                }
                (Kind::Click, "group") => {
                    let name = text.or(stated);
                    let name = name.map_or_else(|| command_name(function, kind), str::to_owned);
                    self.group(function, &name, &handler);
                    self.parts.mount(&holder, "", function);
                }
                (Kind::Celery, "task") => self.task(&given, function, &handler, lines),
                (Kind::Scheduler, "scheduled_job") => {
                    let when = self.when(&given);
                    self.operation(
                        &holder,
                        "schedule",
                        &when,
                        Some(handler.clone()),
                        Vec::new(),
                        lines,
                    );
                }
                _ => {}
            }
        }
        start
    }

    /// `from shop import app`, then `@app.route("/x")`: a router of another file.
    fn imported(
        &self,
        at: usize,
        path: &str,
        method: &str,
        text: Option<&str>,
    ) -> Option<(String, Kind, usize)> {
        let word = self.words.at(at);
        let address = text.is_some_and(|text| text.starts_with('/'));
        let kind = match method {
            "route" if address => Kind::Flask,
            verb if address && METHODS.contains(&verb) => Kind::FastApi,
            "task" => Kind::Celery,
            _ => return None,
        };
        let known = self.facts.imports.iter().any(|import| {
            import.alias.as_deref() == Some(word) || import.names.iter().any(|name| **name == *word)
        });
        (known && path.split('.').count() == 2).then(|| (format!("@{word}"), kind, at + 1))
    }

    /// A decorator that needs no router of the file.
    fn alone(
        &mut self,
        path: &str,
        given: &[Given<'t>],
        handler: &Named,
        function: &str,
        lines: Range<u32>,
    ) {
        let text = given
            .first()
            .filter(|it| it.name.is_empty())
            .and_then(|it| self.text(&it.value));
        let stated = given.iter().find(|it| it.name == "name");
        let text = text.or_else(|| stated.and_then(|it| self.text(&it.value)));
        match path {
            "click.group" | "group" => {
                let name = text.map_or_else(|| command_name(function, Kind::Click), str::to_owned);
                self.parts.either(function);
                self.group(function, &name, handler);
            }
            "click.command" | "command" => {
                // A program if somebody runs it, a command where a group adds it.
                let name = text.map_or_else(|| command_name(function, Kind::Click), str::to_owned);
                let holder = function.to_owned();
                self.parts.either(&holder);
                if let Some(symbol) = self.declared(function) {
                    self.parts.function(&holder, symbol);
                }
                self.parts.own(&holder, &name);
                self.operation(
                    &holder,
                    "command",
                    "",
                    Some(handler.clone()),
                    Vec::new(),
                    lines,
                );
            }
            "shared_task" | "celery.shared_task" => self.task(given, function, handler, lines),
            _ => {}
        }
    }

    /// The symbol of a function of the file.
    fn declared(&self, function: &str) -> Option<u32> {
        let mut known = (0_u32..).zip(&self.facts.symbols);
        known
            .find(|(_, symbol)| *symbol.name == *function && symbol.parent.is_none())
            .map(|(at, _)| at)
    }

    /// A function that is a group of commands.
    fn group(&mut self, function: &str, name: &str, handler: &Named) {
        self.routers.insert(
            (None, function.to_owned()),
            (function.to_owned(), Kind::Click),
        );
        // The name of the program is the one of its script.
        self.parts.own(function, &format!("?{name}"));
        if let Some(symbol) = self.declared(function) {
            self.parts.names(function, symbol);
        }
        self.parts.guard_all(function, handler);
    }

    fn task(&mut self, given: &[Given<'t>], function: &str, handler: &Named, lines: Range<u32>) {
        let stated = given
            .iter()
            .find(|it| it.name == "name")
            .and_then(|it| self.text(&it.value));
        let name = stated.map_or_else(|| format!("{}.{function}", self.module), str::to_owned);
        self.parts.root("jobs");
        self.operation(
            "jobs",
            "job",
            &name,
            Some(handler.clone()),
            Vec::new(),
            lines,
        );
    }

    /// `class Command` of `management/commands/reindex.py`.
    fn managed(&mut self, name: &str) {
        let class = self
            .facts
            .symbols
            .iter()
            .find(|symbol| &*symbol.name == "Command");
        let Some(class) = class else { return };
        let lines = class.line..class.end_line;
        let handler = Named {
            path: "Command.handle".to_owned(),
            scope: None,
            line: class.line,
        };
        self.parts.root("manage.py");
        self.parts.own("manage.py", "manage.py");
        self.operation(
            "manage.py",
            "command",
            name,
            Some(handler),
            Vec::new(),
            lines,
        );
    }

    /// `urlpatterns = [path("api/", include("shop.urls")), path("feed/", views.feed)]`.
    fn patterns(&mut self, at: usize) -> usize {
        let more = self.words.at(at + 1) == "+" || self.words.at(at + 1) == "+=";
        let open = at
            + if more && self.words.at(at + 1) == "+" {
                3
            } else {
                2
            };
        if !more && self.words.at(at + 1) != "=" || self.words.at(open) != "[" {
            return at + 1;
        }
        self.parts.either("urlpatterns");
        let end = self.words.behind(open);
        self.urls(open, "urlpatterns", 0);
        end
    }

    fn urls(&mut self, open: usize, holder: &str, depth: usize) {
        for given in self.words.arguments(open) {
            let (path, call) = self.path(given.start);
            if !matches!(path.as_str(), "path" | "re_path" | "url") || self.words.at(call) != "(" {
                continue;
            }
            let arguments = self.given(call);
            let [first, view, ..] = arguments.as_slice() else {
                continue;
            };
            let Some(text) = self.text(&first.value) else {
                continue;
            };
            // `^tags/$` is an address, too.
            let address = text.strip_prefix('^').unwrap_or(text);
            let address = address.strip_suffix('$').unwrap_or(address);
            let (view_path, view_call) = self.path(view.value.start);
            if view_path == "include" && self.words.at(view_call) == "(" {
                let Some(inner) = self.words.arguments(view_call).into_iter().next() else {
                    continue;
                };
                // `include(("shop.urls", "shop"))`
                let inner = match self.words.at(inner.start) {
                    "(" => self
                        .words
                        .arguments(inner.start)
                        .into_iter()
                        .next()
                        .unwrap_or(inner),
                    _ => inner,
                };
                if let Some(module) = self.text(&inner) {
                    let file = Named {
                        path: format!("module:{module}"),
                        ..Named::default()
                    };
                    self.parts.mount_named(holder, address, &file);
                } else if self.words.at(inner.start) == "[" && depth < 8 {
                    let nested = self.nameless();
                    self.parts.mount(holder, address, &nested);
                    self.urls(inner.start, &nested, depth + 1);
                } else if let Some((child, Kind::Rest, _)) = self.router(inner.start) {
                    self.parts.mount(holder, address, &child);
                } else if self.words.is_word(inner.start) {
                    let mut named = self.named(inner.start);
                    if let Some(router) = named.path.strip_suffix(".urls") {
                        named.path = router.to_owned();
                    }
                    self.parts.mount_named(holder, address, &named);
                }
                continue;
            }
            if self.words.is_word(view.value.start) && self.words.at(view.value.start) != "lambda" {
                let lines = self.words.line(given.start)..self.words.line(given.end - 1);
                let named = self.view(&view.value);
                self.operation(holder, "ANY", address, Some(named), Vec::new(), lines);
            }
        }
    }
}

/// `sync-all` for a function `sync_all_cmd`, as click 8.2 and typer name commands.
fn command_name(function: &str, kind: Kind) -> String {
    let mut name = function;
    if kind == Kind::Click {
        for ending in ["_command", "_cmd", "_group", "_grp"] {
            name = name.strip_suffix(ending).unwrap_or(name);
        }
    }
    name.to_lowercase().replace('_', "-")
}
