//! What Go programs register: addresses with net/http, gorilla/mux, chi, gin, echo and fiber,
//! commands with cobra and urfave/cli, jobs with asynq and cron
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

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Http,
    Gorilla,
    Chi,
    Gin,
    Echo,
    Fiber,
    Asynq,
    Cron,
}

/// What a framework is told by.
struct Framework {
    import: &'static str,
    kind: Kind,
    /// Constructors of applications.
    roots: &'static [&'static str],
    /// Constructors of routers that hang anywhere.
    routers: &'static [&'static str],
    /// Types of parameters.
    types: &'static [&'static str],
}

const FRAMEWORKS: [Framework; 8] = [
    Framework {
        import: "\"net/http\"",
        kind: Kind::Http,
        roots: &[],
        routers: &["http.NewServeMux"],
        types: &["http.ServeMux"],
    },
    Framework {
        import: "gorilla/mux",
        kind: Kind::Gorilla,
        roots: &[],
        routers: &["mux.NewRouter"],
        types: &["mux.Router"],
    },
    Framework {
        import: "go-chi/chi",
        kind: Kind::Chi,
        roots: &[],
        routers: &["chi.NewRouter", "chi.NewMux"],
        types: &["chi.Router", "chi.Mux"],
    },
    Framework {
        import: "gin-gonic/gin",
        kind: Kind::Gin,
        roots: &["gin.Default", "gin.New"],
        routers: &[],
        types: &[
            "gin.RouterGroup",
            "gin.Engine",
            "gin.IRouter",
            "gin.IRoutes",
        ],
    },
    Framework {
        import: "labstack/echo",
        kind: Kind::Echo,
        roots: &["echo.New"],
        routers: &[],
        types: &["echo.Group", "echo.Echo"],
    },
    Framework {
        import: "gofiber/fiber",
        kind: Kind::Fiber,
        roots: &["fiber.New"],
        routers: &[],
        types: &["fiber.Router", "fiber.App", "fiber.Group"],
    },
    Framework {
        import: "hibiken/asynq",
        kind: Kind::Asynq,
        roots: &["asynq.NewServeMux"],
        routers: &[],
        types: &["asynq.ServeMux"],
    },
    Framework {
        import: "robfig/cron",
        kind: Kind::Cron,
        roots: &["cron.New"],
        routers: &[],
        types: &["cron.Cron"],
    },
];

const METHODS: [&str; 9] = [
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "CONNECT", "TRACE",
];

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let known: Vec<usize> = (0..FRAMEWORKS.len())
        .filter(|&at| states(FRAMEWORKS[at].import))
        .collect();
    let (cobra, urfave) = (states("spf13/cobra"), states("urfave/cli"));
    // Every server imports net/http; few files register with it.
    let http = known.iter().any(|&at| FRAMEWORKS[at].kind == Kind::Http);
    let registers = ["HandleFunc", ".Handle(", "ServeMux"]
        .iter()
        .any(|word| states(word));
    if !cobra && !urfave && (known.is_empty() || http && known.len() == 1 && !registers) {
        return;
    }
    let mut reader = Reader {
        words: Paired::new(source, Lexer::new(source.as_bytes())),
        scopes: Scopes::new(spans),
        known,
        routers: FastMap::default(),
        closures: Vec::new(),
        parts: Parts::default(),
        facts,
        made: 0,
    };
    if cobra {
        reader.cobra();
    }
    if urfave {
        reader.urfave();
    }
    if !reader.known.is_empty() {
        reader.constructors();
        reader.calls();
    }
    reader.parts.keep_slash();
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

struct Reader<'t, 'f> {
    words: Paired<'t>,
    scopes: Scopes<'f>,
    /// Places in `FRAMEWORKS` that the file imports.
    known: Vec<usize>,
    /// Routers by the function around them and their name; those of a field by `.name`.
    routers: FastMap<(Option<u32>, String), (String, Kind)>,
    /// `func(r chi.Router) { .. }`: the tokens, the name and the router that it gets.
    closures: Vec<(Range<usize>, &'t str, String, Kind)>,
    parts: Parts,
    facts: &'f mut Facts,
    made: usize,
}

impl<'t> Reader<'t, '_> {
    /// The function around a token.
    fn function(&self, at: usize) -> Option<u32> {
        let mut scope = self.scopes.at(self.words.start(at));
        while let Some(symbol) = scope {
            let symbol_facts = &self.facts.symbols[symbol as usize];
            if matches!(symbol_facts.kind(), SymKind::Fn | SymKind::Method) {
                return scope;
            }
            scope = symbol_facts.parent;
        }
        None
    }

    fn nameless(&mut self) -> String {
        self.made += 1;
        format!("#{}", self.made)
    }

    /// A dotted name from its first word on, and the token behind it.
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

    fn text(&self, given: &Range<usize>) -> Option<&'t str> {
        let token = self
            .words
            .tokens
            .get(given.start)
            .filter(|_| given.len() == 1)?;
        matches!(token.kind, Tok::Str | Tok::RawStr)
            .then(|| self.words.quoted(given.start).map_or("", |(_, text)| text))
    }

    /// `baseURL + "/users/" + id`: the texts with the constants between them.
    fn joined(&self, given: &Range<usize>) -> Option<String> {
        let mut whole = String::new();
        let mut at = given.start;
        let mut literal = false;
        while at < given.end {
            if let Some(text) = self.text(&(at..at + 1)) {
                whole.push_str(text);
                literal = true;
                at += 1;
            } else {
                let (name, behind) = self.path(at);
                if !self.words.is_word(at) || self.words.at(behind) == "(" {
                    return None;
                }
                whole.push(CONSTANT);
                whole.push_str(&name);
                whole.push(CONSTANT);
                at = behind;
            }
            if at < given.end {
                if self.words.at(at) != "+" {
                    return None;
                }
                at += 1;
            }
        }
        literal.then_some(whole)
    }

    /// Routers that a constructor makes or a function gets, before their first use.
    fn constructors(&mut self) {
        for at in 0..self.words.count() {
            if !self.words.is_word(at) || matches!(self.words.before(at, 1), "." | "func") {
                continue;
            }
            let (path, behind) = self.path(at);
            for place in self.known.clone() {
                let Framework {
                    kind,
                    roots,
                    routers,
                    types,
                    ..
                } = FRAMEWORKS[place];
                let root = roots.contains(&path.as_str());
                if (root || routers.contains(&path.as_str())) && self.words.at(behind) == "(" {
                    self.constructed(at, kind, root);
                } else if types.contains(&path.as_str()) {
                    self.typed(at, kind);
                }
            }
        }
    }

    /// `r := chi.NewRouter()`, `s.router = gin.New()`, `router: chi.NewRouter()`.
    fn constructed(&mut self, at: usize, kind: Kind, root: bool) {
        let sign = self.words.before(at, 1);
        let mut name = at.saturating_sub(2);
        if self.words.at(name) == ":" {
            name = name.saturating_sub(1);
        }
        if !matches!(sign, "=" | ":" | ":=") || !self.words.is_word(name) {
            return;
        }
        let field = sign == ":" || self.words.before(name, 1) == ".";
        let word = self.words.at(name);
        let scope = self.function(at).filter(|_| !field);
        let key = if field {
            format!(".{word}")
        } else {
            word.to_owned()
        };
        let holder = holder_name(scope, &key);
        self.routers.insert((scope, key), (holder.clone(), kind));
        if root {
            self.parts.root(&holder);
        } else {
            self.parts.either(&holder);
        }
        // `return r`
        if let Some(function) = scope {
            let returned = (at..self.words.count())
                .take_while(|&at| self.function(at) == Some(function))
                .any(|at| self.words.at(at) == "return" && self.words.at(at + 1) == word);
            if returned {
                self.parts.function(&holder, function);
            }
        }
    }

    /// `func Register(r *gin.RouterGroup)`.
    fn typed(&mut self, at: usize, kind: Kind) {
        let steps = 1 + usize::from(self.words.before(at, 1) == "*");
        let Some(name) = at.checked_sub(steps) else {
            return;
        };
        let word = self.words.at(name);
        let before = self.words.before(name, 1);
        if !self.words.is_word(name) || !matches!(before, "(" | ",") {
            return;
        }
        let Some(function) = self.function(at) else {
            return;
        };
        // A parameter of the function itself, none of a closure inside.
        let head = &self.facts.symbols[function as usize];
        if self.words.line(at) > head.line + 8 || !head.signature.contains(word) {
            return;
        }
        let holder = holder_name(Some(function), word);
        self.routers
            .insert((Some(function), word.to_owned()), (holder.clone(), kind));
        self.parts.function(&holder, function);
    }

    /// The router that a word means, and the token behind its name.
    fn router(&self, at: usize) -> Option<(String, Kind, usize)> {
        if !self.words.is_word(at) || self.words.before(at, 1) == "." {
            return None;
        }
        let word = self.words.at(at);
        let inside = self.closures.iter().rev();
        let mut inside = inside.filter(|(range, name, ..)| *name == word && range.contains(&at));
        if let Some((_, _, holder, kind)) = inside.next() {
            return Some((holder.clone(), *kind, at + 1));
        }
        for scope in [self.function(at), None] {
            if let Some((holder, kind)) = self.routers.get(&(scope, word.to_owned())) {
                return Some((holder.clone(), *kind, at + 1));
            }
        }
        // `s.router`
        if self.words.at(at + 1) == "." && self.words.is_word(at + 2) {
            let field = format!(".{}", self.words.at(at + 2));
            let (holder, kind) = self.routers.get(&(None, field))?;
            return Some((holder.clone(), *kind, at + 3));
        }
        // `http.HandleFunc(..)` registers with the router of the package.
        let http = word == "http"
            && self.words.at(at + 1) == "."
            && matches!(self.words.at(at + 2), "Handle" | "HandleFunc")
            && self
                .known
                .iter()
                .any(|&place| FRAMEWORKS[place].kind == Kind::Http);
        http.then(|| ("http".to_owned(), Kind::Http, at + 1))
    }

    fn calls(&mut self) {
        let mut at = 0;
        let mut package = false;
        while at < self.words.count() {
            if let Some((holder, kind, behind)) = self.router(at) {
                if holder == "http" && !package {
                    package = true;
                    self.parts.root("http");
                }
                if self.words.at(behind) == "." {
                    let (made, _) = self.chain(&holder, kind, behind);
                    // `v1 := r.Group("/v1")`
                    let sign = self.words.before(at, 1);
                    let name = at.saturating_sub(if self.words.before(at, 2) == ":" {
                        3
                    } else {
                        2
                    });
                    if made != holder && matches!(sign, "=" | ":=") && self.words.is_word(name) {
                        let field = self.words.before(name, 1) == ".";
                        let word = self.words.at(name);
                        let scope = self.function(at).filter(|_| !field);
                        let key = if field {
                            format!(".{word}")
                        } else {
                            word.to_owned()
                        };
                        self.routers.insert((scope, key), (made, kind));
                    }
                }
            } else if self.words.is_word(at) && self.words.before(at, 1) != "." {
                self.handed(at);
            }
            at += 1;
        }
    }

    /// `users.Register(v1.Group("/users"))`: a function gets a router.
    fn handed(&mut self, at: usize) {
        let (path, open) = self.path(at);
        if self.words.at(open) != "(" || path == "func" {
            return;
        }
        for given in self.words.arguments(open) {
            let Some((holder, kind, behind)) = self.router(given.start) else {
                continue;
            };
            let child = match self.words.at(behind) {
                // Its calls are read when the walk comes to them; here only what they make.
                "." if matches!(self.words.at(behind + 1), "Group" | "PathPrefix" | "With") => {
                    self.chain(&holder, kind, behind).0
                }
                _ if behind >= given.end => holder,
                _ => continue,
            };
            let named = self.named(at);
            self.parts.mount_named(&child, "", &named);
        }
    }

    /// The calls on a router one after the other; returns the router that they end with.
    fn chain(&mut self, holder: &str, kind: Kind, at: usize) -> (String, usize) {
        let mut holder = holder.to_owned();
        let mut at = at;
        while self.words.at(at) == "." && self.words.at(at + 2) == "(" {
            let method = self.words.at(at + 1);
            let open = at + 2;
            let end = self.words.behind(open);
            let given = self.words.arguments(open);
            let first = given.first().and_then(|it| self.text(it));
            let upper = method.to_ascii_uppercase();
            let verb = METHODS.iter().find(|verb| **verb == upper);
            let call = at + 1..end;
            match (kind, method) {
                (Kind::Http | Kind::Gorilla | Kind::Chi | Kind::Asynq, "HandleFunc" | "Handle") => {
                    let mut verbs = vec!["ANY"];
                    // `.Methods("GET", "POST")` of gorilla
                    if kind == Kind::Gorilla {
                        let mut next = end;
                        while self.words.at(next) == "." && self.words.at(next + 2) == "(" {
                            if self.words.at(next + 1) == "Methods" {
                                let stated = self.words.arguments(next + 2);
                                verbs = stated.iter().filter_map(|it| self.method(it)).collect();
                            }
                            next = self.words.behind(next + 2);
                        }
                    }
                    if kind == Kind::Asynq {
                        verbs = vec!["job"];
                    }
                    for verb in verbs {
                        self.handle(&holder, kind, verb, &given, call.clone());
                    }
                }
                (Kind::Chi, "Method" | "MethodFunc")
                | (Kind::Gin, "Handle")
                | (Kind::Echo | Kind::Fiber, "Add") => {
                    if let Some(verb) = given.first().and_then(|it| self.method(it)) {
                        self.handle(&holder, kind, verb, &given[1..], call);
                    }
                }
                (Kind::Gin | Kind::Echo, "Any") | (Kind::Fiber, "All") => {
                    self.handle(&holder, kind, "ANY", &given, call);
                }
                (Kind::Cron, "AddFunc" | "AddJob") => {
                    self.handle(&holder, kind, "schedule", &given, call);
                }
                (Kind::Gin | Kind::Echo, _) if verb.is_some_and(|verb| *verb == method) => {
                    self.handle(&holder, kind, &upper, &given, call);
                }
                (Kind::Chi | Kind::Fiber, _) if verb.is_some_and(|verb| *verb != method) => {
                    self.handle(&holder, kind, &upper, &given, call);
                }
                (Kind::Chi | Kind::Fiber, "Route") => {
                    if let (Some(prefix), Some(body)) = (first, given.get(1)) {
                        let inner = self.nameless();
                        self.parts.mount(&holder, prefix, &inner);
                        self.closure(body.clone(), &inner, kind);
                    }
                }
                (Kind::Chi, "Group") => {
                    if let Some(body) = given.first() {
                        let inner = self.nameless();
                        self.parts.mount(&holder, "", &inner);
                        self.closure(body.clone(), &inner, kind);
                    }
                }
                (Kind::Chi, "With") => {
                    let inner = self.nameless();
                    self.parts.mount(&holder, "", &inner);
                    self.guard(&inner, &given);
                    holder = inner;
                }
                (Kind::Chi | Kind::Fiber, "Mount") => {
                    if let (Some(prefix), Some(child)) = (first, given.get(1)) {
                        self.mount(&holder, prefix, child);
                    }
                }
                (Kind::Gin | Kind::Echo | Kind::Fiber, "Group") => {
                    let Some(prefix) = first else {
                        return (holder, end);
                    };
                    let inner = self.nameless();
                    self.parts.mount(&holder, prefix, &inner);
                    self.guard(&inner, &given[1..]);
                    holder = inner;
                }
                // `r.Methods("POST").Path("/b").HandlerFunc(create)`
                (Kind::Gorilla, "Methods" | "Path") => {
                    let (mut path, mut verbs, mut answer) = (None, vec!["ANY"], None);
                    let mut next = at;
                    while self.words.at(next) == "." && self.words.at(next + 2) == "(" {
                        let given = self.words.arguments(next + 2);
                        match self.words.at(next + 1) {
                            "Methods" => {
                                verbs = given.iter().filter_map(|it| self.method(it)).collect();
                            }
                            "Path" => path = given.first().cloned(),
                            "HandlerFunc" | "Handler" => answer = given.first().cloned(),
                            _ => {}
                        }
                        next = self.words.behind(next + 2);
                    }
                    if let (Some(path), Some(answer)) = (path, answer) {
                        for verb in verbs {
                            let given = [path.clone(), answer.clone()];
                            self.handle(&holder, kind, verb, &given, at + 1..next);
                        }
                    }
                    return (holder, next);
                }
                (Kind::Gorilla, "PathPrefix") => {
                    let Some(prefix) = first else {
                        return (holder, end);
                    };
                    let inner = self.nameless();
                    self.parts.mount(&holder, prefix, &inner);
                    holder = inner;
                }
                (_, "Use") => {
                    let rest = if first.is_some() {
                        &given[1..]
                    } else {
                        &given[..]
                    };
                    for it in rest {
                        if let Some(named) = self.callee(it) {
                            self.parts.guard(&holder, &named, first.unwrap_or(""));
                        }
                    }
                }
                _ => {}
            }
            at = end;
        }
        (holder, at)
    }

    /// `"GET"`, `http.MethodGet`.
    fn method(&self, given: &Range<usize>) -> Option<&'static str> {
        let written = match self.text(given) {
            Some(text) => text.to_ascii_uppercase(),
            None => {
                let (path, _) = self.path(given.start);
                path.strip_prefix("http.Method")?.to_ascii_uppercase()
            }
        };
        METHODS.into_iter().find(|verb| **verb == written)
    }

    fn guard(&mut self, holder: &str, given: &[Range<usize>]) {
        for it in given {
            if let Some(named) = self.callee(it) {
                self.parts.guard(holder, &named, "");
            }
        }
    }

    /// `auth`, `users.Auth(true)`: the function that runs or makes what runs.
    fn callee(&self, given: &Range<usize>) -> Option<Named> {
        let plain = self.words.is_word(given.start) && self.words.at(given.start) != "func";
        plain.then(|| self.named(given.start))
    }

    /// `func(r chi.Router) { .. }`.
    fn closure(&mut self, body: Range<usize>, inner: &str, kind: Kind) {
        if self.words.at(body.start) == "func" && self.words.is_word(body.start + 2) {
            let name = self.words.at(body.start + 2);
            self.closures.push((body, name, inner.to_owned(), kind));
        } else if let Some(named) = self.callee(&body) {
            self.parts.mount_named(inner, "", &named);
        }
    }

    /// Hangs a router into another one: a variable, `adminRouter()`, `h.Routes()`.
    fn mount(&mut self, holder: &str, prefix: &str, child: &Range<usize>) {
        if let Some((inner, _, behind)) = self.router(child.start)
            && behind >= child.end
        {
            self.parts.mount(holder, prefix, &inner);
        } else if let Some(named) = self.callee(child) {
            self.parts.mount_named(holder, prefix, &named);
        }
    }

    /// One registration: `given` are the address, then handlers and guards.
    fn handle(
        &mut self,
        holder: &str,
        kind: Kind,
        verb: &str,
        given: &[Range<usize>],
        call: Range<usize>,
    ) {
        let Some((first, rest)) = given.split_first().filter(|(_, rest)| !rest.is_empty()) else {
            return;
        };
        let constant;
        let mut path = match self.text(first) {
            Some(text) => text,
            // `mux.HandleFunc(TypeEmail, send)`: a constant.
            None if self.words.is_word(first.start) && self.path(first.start).1 == first.end => {
                constant = format!("={}", self.path(first.start).0);
                &constant
            }
            None => {
                let Some(joined) = self.joined(first) else {
                    return;
                };
                constant = joined;
                &constant
            }
        };
        let mut verb = verb;
        // `"GET example.com/users/{id}"` of net/http
        if matches!(kind, Kind::Http) {
            if let Some((method, rest)) = path.split_once(' ')
                && let Some(known) = METHODS.into_iter().find(|known| *known == method)
            {
                (verb, path) = (known, rest.trim_start());
            }
            path = path.find('/').map_or(path, |at| {
                if path.starts_with('=') {
                    path
                } else {
                    &path[at..]
                }
            });
        }
        let (handler, before) = match kind {
            // The second argument answers, middleware follows.
            Kind::Echo => (rest[0].clone(), &rest[1..]),
            _ => (rest[rest.len() - 1].clone(), &rest[..rest.len() - 1]),
        };
        let mut guards: Vec<Named> = before.iter().filter_map(|it| self.callee(it)).collect();
        // `mux.Handle("/api/", http.StripPrefix("/api", api))`, `mux.Handle("/api/", api)`
        if matches!(kind, Kind::Http | Kind::Chi | Kind::Gorilla) {
            // `auth(http.StripPrefix("/api", api))`: a router inside of what runs before it.
            let mut wrapped = handler.clone();
            let mut prefix = "";
            let mut around: Vec<Named> = Vec::new();
            loop {
                if let Some((inner, _, behind)) = self.router(wrapped.start)
                    && behind >= wrapped.end
                {
                    let mut child = inner;
                    if !around.is_empty() {
                        let guarded = self.nameless();
                        for guard in &around {
                            self.parts.guard(&guarded, guard, "");
                        }
                        self.parts.mount(&guarded, "", &child);
                        child = guarded;
                    }
                    self.parts.mount(holder, prefix, &child);
                    return;
                }
                let (name, open) = self.path(wrapped.start);
                let inner = self.words.arguments(open);
                let Some(last) = inner
                    .last()
                    .filter(|_| self.words.at(open) == "(" && open < wrapped.end)
                else {
                    break;
                };
                if name == "http.StripPrefix" {
                    prefix = self.text(&inner[0]).unwrap_or("");
                } else {
                    around.push(self.named(wrapped.start));
                }
                wrapped = last.clone();
            }
        }
        let named = self.handler(handler.clone(), &mut guards);
        let around = self.scopes.at(self.words.start(call.start));
        let lines = self.words.line(call.start)..self.words.line(call.end - 1);
        let operation = Operation {
            kind: verb,
            path,
            holder,
            handler: named,
            guards,
            note: String::new(),
            lines,
        };
        let symbol = self.parts.operation(self.facts, operation);
        if self.words.at(handler.start) == "func" {
            let body =
                self.words.start(handler.start) as u32..self.words.tokens[handler.end - 1].end;
            adopt(self.facts, symbol, body, around);
        }
    }

    /// Whether an argument passes a function: `show`, `auth(show)`, none that is called.
    fn is_function(&self, given: Range<usize>) -> bool {
        let mut given = given;
        loop {
            if self.words.at(given.start) == "func" {
                return true;
            }
            let (name, behind) = self.path(given.start);
            if behind >= given.end {
                let last = name.rsplit('.').next().unwrap_or(&name);
                return self.facts.symbols.iter().any(|symbol| {
                    *symbol.name == *last && matches!(symbol.kind(), SymKind::Fn | SymKind::Method)
                });
            }
            let inner = self.words.arguments(behind);
            match inner.last().filter(|_| self.words.at(behind) == "(") {
                Some(_) if name == "http.HandlerFunc" => return true,
                Some(last) => given = last.clone(),
                None => return false,
            }
        }
    }

    /// The function that answers. What is wrapped around it runs before.
    fn handler(&self, given: Range<usize>, guards: &mut Vec<Named>) -> Option<Named> {
        if self.words.at(given.start) == "func" || !self.words.is_word(given.start) {
            return None;
        }
        let (path, open) = self.path(given.start);
        if self.words.at(open) != "(" || open >= given.end {
            return Some(self.named(given.start));
        }
        let inner = self.words.arguments(open);
        let convert = matches!(
            path.as_str(),
            "http.HandlerFunc"
                | "gin.WrapF"
                | "gin.WrapH"
                | "echo.WrapHandler"
                | "adaptor.HTTPHandler"
                | "adaptor.HTTPHandlerFunc"
                | "asynq.HandlerFunc"
                | "cron.FuncJob"
        );
        let Some(single) = inner.last().filter(|_| convert || inner.len() == 1) else {
            return Some(self.named(given.start));
        };
        // `auth(show)` wraps a function, `show(db)` makes one.
        if !convert && !self.is_function(single.clone()) {
            return Some(self.named(given.start));
        }
        if !convert {
            guards.push(self.named(given.start));
        }
        self.handler(single.clone(), guards)
    }

    /// `&cobra.Command{Use: "run <id>", Run: run}`, `parent.AddCommand(child)`, `root.Execute()`.
    fn cobra(&mut self) {
        let mut holders: FastMap<(Option<u32>, &'t str), String> = FastMap::default();
        let mut literals: Vec<(usize, String)> = Vec::new();
        for at in 0..self.words.count() {
            if self.words.at(at) != "cobra"
                || self.path(at).0 != "cobra.Command"
                || self.words.at(at + 3) != "{"
            {
                continue;
            }
            let start = at - usize::from(self.words.before(at, 1) == "&");
            let scope = self.function(at);
            let mut name = start.saturating_sub(2);
            if self.words.at(name) == ":" {
                name = name.saturating_sub(1);
            }
            let assigned =
                matches!(self.words.before(start, 1), "=" | ":=") && self.words.is_word(name);
            let returned = self.words.before(start, 1) == "return";
            let holder = if assigned {
                let word = self.words.at(name);
                let holder = holder_name(scope, word);
                holders.insert((scope, word), holder.clone());
                holder
            } else {
                self.nameless()
            };
            let word = if assigned { self.words.at(name) } else { "" };
            let hands = |at: usize| {
                let value = at + 1 + usize::from(self.words.at(at + 1) == "&");
                self.words.at(at) == "return" && self.words.at(value) == word
            };
            if let Some(function) = scope
                && (returned
                    || (at..self.words.count())
                        .take_while(|&at| self.function(at) == Some(function))
                        .any(hands))
            {
                self.parts.function(&holder, function);
            }
            literals.push((at + 3, holder));
        }
        // `func initBench(root *cobra.Command)`
        for at in 0..self.words.count() {
            let typed = self.words.at(at) == "cobra"
                && self.words.at(at + 2) == "Command"
                && self.words.before(at, 1) == "*"
                && matches!(self.words.at(at + 3), ")" | ",")
                && at >= 3
                && matches!(self.words.before(at, 3), "(" | ",");
            if let Some(function) = self.function(at).filter(|_| typed) {
                let word = self.words.at(at - 2);
                let own = &self.facts.symbols[function as usize];
                // `func(cmd *cobra.Command, args []string)` runs a command.
                if self.words.at(at + 3) == ")"
                    && own.signature.contains(&format!("{word} *cobra.Command"))
                {
                    let holder = holder_name(Some(function), word);
                    self.parts.function(&holder, function);
                    holders.insert((Some(function), word), holder);
                }
            }
        }
        // `func commands() []*cobra.Command { return []*cobra.Command{newUser(), syncCmd} }`
        for at in 0..self.words.count() {
            let list = self.words.at(at) == "cobra"
                && self.words.at(at + 2) == "Command"
                && self.words.at(at + 3) == "{"
                && self.words.before(at, 2) == "]"
                && self.words.before(at, 4) == "return";
            if let Some(function) = self.function(at).filter(|_| list) {
                let holder = self.nameless();
                self.parts.function(&holder, function);
                for given in self.words.arguments(at + 3) {
                    if let Some(child) = self.literal(&holders, given.start) {
                        self.parts.mount(&holder, "", &child);
                    } else if let Some(named) = self.callee(&given) {
                        self.parts.mount_named(&holder, "", &named);
                    }
                }
            }
        }
        for (open, holder) in &literals {
            self.command(
                *open,
                holder,
                "Use",
                &["PersistentPreRun", "PersistentPreRunE"],
                &["PreRun", "PreRunE"],
                &["Run", "RunE"],
            );
        }
        for at in 0..self.words.count() {
            let method = self.words.at(at);
            // `initBench(rootCmd)`
            if self.words.is_word(at)
                && self.words.at(at + 1) == "("
                && !matches!(self.words.before(at, 1), "." | "func")
                && let [only] = self.words.arguments(at + 1).as_slice()
                && let Some(parent) = self.literal(&holders, only.end - 1)
                && (only.len() == 1 || only.len() == 2 && self.words.at(only.start) == "&")
            {
                let named = self.named(at);
                self.parts.mount_named(&parent, "", &named);
                continue;
            }
            if self.words.before(at, 1) != "." || self.words.at(at + 1) != "(" {
                continue;
            }
            // `newRoot().Execute()`
            if method.starts_with("Execute") && self.words.before(at, 2) == ")" {
                let made = (0..at)
                    .rev()
                    .find(|&open| self.words.at(open) == "(" && self.words.behind(open) == at - 1);
                if let Some(name) = made.and_then(|open| open.checked_sub(1)) {
                    self.parts.root(&format!("@{}", self.words.at(name)));
                }
                continue;
            }
            let mut start = at.saturating_sub(2);
            while self.words.before(start, 1) == "." && start >= 2 {
                start -= 2;
            }
            if !self.words.is_word(start) {
                continue;
            }
            let path: String = (start..at - 1).map(|at| self.words.at(at)).collect();
            let parent = self
                .literal(&holders, start)
                .unwrap_or_else(|| format!("@{path}"));
            match method {
                "AddCommand" => {
                    for given in self.words.arguments(at + 1) {
                        let inline = literals
                            .iter()
                            .find(|(open, _)| given.contains(open) && *open <= given.start + 4);
                        if let Some((_, child)) = inline {
                            self.parts.mount(&parent, "", child);
                        } else if let Some(child) = self
                            .literal(&holders, given.start)
                            .filter(|_| given.len() == 1)
                        {
                            self.parts.mount(&parent, "", &child);
                        } else if let Some(named) = self.callee(&given) {
                            self.parts.mount_named(&parent, "", &named);
                        }
                    }
                }
                "Execute" | "ExecuteC" | "ExecuteContext" | "ExecuteContextC" => {
                    self.parts.root(&parent)
                }
                _ => {}
            }
        }
    }

    /// The command that a variable holds: of the function around it, else of the file.
    fn literal(
        &self,
        holders: &FastMap<(Option<u32>, &'t str), String>,
        at: usize,
    ) -> Option<String> {
        let word = self.words.at(at);
        let known = holders.get(&(self.function(at), word));
        known.or_else(|| holders.get(&(None, word))).cloned()
    }

    /// The fields of a command literal.
    fn command(
        &mut self,
        open: usize,
        holder: &str,
        name: &str,
        persistent: &[&str],
        before: &[&str],
        runs: &[&str],
    ) -> Option<Range<usize>> {
        let mut guards = Vec::new();
        let mut handler = None;
        let mut children = None;
        let mut note = String::new();
        for part in self.words.arguments(open) {
            let (key, value) = (self.words.at(part.start), part.start + 2..part.end);
            if self.words.at(part.start + 1) != ":" || value.is_empty() {
                continue;
            }
            if key == name {
                let word = self.text(&value).unwrap_or("").split_whitespace().next();
                self.parts.own(holder, word.unwrap_or(""));
            } else if persistent.contains(&key) {
                if let Some(named) = self.callee(&value) {
                    // The nearest one of cobra replaces those above.
                    if key.starts_with("Persistent") {
                        let above = Named {
                            path: "^*".to_owned(),
                            ..named.clone()
                        };
                        self.parts.guard(holder, &above, "");
                    }
                    self.parts.guard(holder, &named, "");
                }
            } else if before.contains(&key) {
                guards.extend(self.callee(&value));
            } else if runs.contains(&key) {
                handler = Some(value);
            } else if key == "Aliases" {
                let open = value.clone().find(|&at| self.words.at(at) == "{");
                let words = open.map_or(Vec::new(), |open| self.words.arguments(open));
                let words: Vec<&str> = words.iter().filter_map(|it| self.text(it)).collect();
                note = format!("alias {}", words.join(" "));
            } else if matches!(key, "Commands" | "Subcommands") {
                children = Some(value);
            }
        }
        if let Some(handler) = handler {
            let named = self.handler(handler.clone(), &mut guards);
            let around = self.scopes.at(self.words.start(open));
            let lines = self.words.line(open)..self.words.line(self.words.behind(open) - 1);
            let operation = Operation {
                kind: "command",
                path: "",
                holder,
                handler: named,
                guards,
                note,
                lines,
            };
            let symbol = self.parts.operation(self.facts, operation);
            if self.words.at(handler.start) == "func" {
                let body =
                    self.words.start(handler.start) as u32..self.words.tokens[handler.end - 1].end;
                adopt(self.facts, symbol, body, around);
            }
        }
        children
    }

    /// `cli.Command{Name: "x", Commands: []*cli.Command{{..}}}`: a tree in one literal.
    fn urfave(&mut self) {
        let mut holders: FastMap<&'t str, String> = FastMap::default();
        let literal = |reader: &Self, at: usize| {
            let words = &reader.words;
            let star = usize::from(words.before(at, 1) == "*");
            words.at(at) == "cli"
                && matches!(words.at(at + 2), "Command" | "App")
                && words.at(at + 3) == "{"
                // `[]*cli.Command{..}`, `func serve() *cli.Command {`
                && !matches!(words.before(at, 1 + star), "]" | ")")
        };
        // `var serveCmd = &cli.Command{..}`
        for at in 0..self.words.count() {
            if literal(self, at) {
                let start = at - usize::from(self.words.before(at, 1) == "&");
                let name = start.checked_sub(if self.words.before(start, 2) == ":" {
                    3
                } else {
                    2
                });
                let name = name.filter(|&name| {
                    matches!(self.words.before(start, 1), "=" | ":=") && self.words.is_word(name)
                });
                if let Some(name) = name {
                    holders.insert(self.words.at(name), format!("var:{at}"));
                }
            }
        }
        let mut at = 0;
        while at < self.words.count() {
            if literal(self, at) {
                let holder = format!("var:{at}");
                self.parts.either(&holder);
                let start = at - usize::from(self.words.before(at, 1) == "&");
                if self.words.before(start, 1) == "return"
                    && let Some(function) = self.function(at)
                {
                    self.parts.function(&holder, function);
                }
                self.tree(at + 3, &holder, 0, &holders);
                at = self.words.behind(at + 3);
            } else {
                at += 1;
            }
        }
    }

    fn tree(
        &mut self,
        open: usize,
        holder: &str,
        depth: usize,
        holders: &FastMap<&'t str, String>,
    ) {
        let children = self.command(open, holder, "Name", &["Before"], &[], &["Action"]);
        let Some(children) = children.filter(|_| depth < 12) else {
            return;
        };
        let Some(list) = children.clone().find(|&at| self.words.at(at) == "{") else {
            return;
        };
        for child in self.words.arguments(list) {
            // `serveCmd`, `serve()`
            if let Some(known) = holders.get(self.words.at(child.start)) {
                self.parts.mount(holder, "", known);
                continue;
            }
            let open = child.clone().find(|&at| self.words.at(at) == "{");
            let Some(open) = open.filter(|_| {
                !self.words.is_word(child.start) || self.words.at(child.start) == "cli"
            }) else {
                if let Some(named) = self.callee(&child) {
                    self.parts.mount_named(holder, "", &named);
                }
                continue;
            };
            let inner = self.nameless();
            self.parts.mount(holder, "", &inner);
            self.tree(open, &inner, depth + 1, holders);
        }
    }
}

/// Routers of a function are told apart from those of the file.
fn holder_name(scope: Option<u32>, name: &str) -> String {
    scope.map_or_else(|| name.to_owned(), |scope| format!("{scope}:{name}"))
}
