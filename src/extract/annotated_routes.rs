//! What annotations, attributes and decorators register: Spring, Micronaut, JAX-RS, picocli and
//! Quartz, NestJS, controllers of ASP.NET Core, Symfony (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts};
use super::routes::CONSTANT;
use crate::domain::facts::{Facts, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastMap;
use std::ops::Range;

/// Words one of which stands in each file that registers something this way.
const SIGNALS: [&str; 19] = [
    "jakarta.ws.rs",
    "javax.ws.rs",
    "Mapping",
    "@Controller",
    "@Path",
    "@ApplicationPath",
    "@Scheduled",
    "@Command",
    "@Get(",
    "@Post(",
    "@Cron",
    "@Module",
    "setGlobalPrefix",
    "[Route",
    "[Http",
    "#[Route",
    "#[AsCommand",
    "@Resolver",
    "@Processor",
];

const VERBS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

pub(super) fn add(file_type: FileType, source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    if !SIGNALS.iter().any(|word| states(word)) {
        return;
    }
    let bytes = source.as_bytes();
    let tokens: Vec<Token> = match file_type {
        #[cfg(any(feature = "lang-javascript", feature = "lang-typescript"))]
        FileType::TypeScript | FileType::JavaScript => Lexer::new_ts(bytes).collect(),
        #[cfg(feature = "lang-kotlin")]
        FileType::Kotlin => Lexer::new_kt(bytes).collect(),
        #[cfg(feature = "lang-csharp")]
        FileType::CSharp => Lexer::new_cs(bytes).collect(),
        _ => Lexer::new(bytes).collect(),
    };
    let mut reader = Reader {
        words: Paired::new(source, tokens.into_iter()),
        scopes: Scopes::new(spans),
        file_type,
        classes: FastMap::default(),
        parts: Parts::default(),
        facts,
        micronaut: states("io.micronaut"),
        jaxrs: states("ws.rs"),
    };
    reader.read();
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

/// `@Get("/x")`, `[HttpGet("x")]`, `#[Route('/x')]`.
#[derive(Clone)]
struct Mark<'t> {
    name: &'t str,
    /// The token of the name.
    at: usize,
    given: Vec<(&'t str, Range<usize>)>,
}

/// What the marks of a class say about its methods.
#[derive(Clone, Default)]
struct Class {
    /// Its router, none for a client or a class that answers nothing.
    router: Option<String>,
    guards: Vec<Named>,
    name: String,
    /// Whether it states its own route.
    routed: bool,
}

struct Reader<'t, 'f> {
    words: Paired<'t>,
    scopes: Scopes<'f>,
    file_type: FileType,
    /// By symbol.
    classes: FastMap<u32, Class>,
    parts: Parts,
    facts: &'f mut Facts,
    micronaut: bool,
    jaxrs: bool,
}

impl<'t> Reader<'t, '_> {
    fn read(&mut self) {
        let mut at = 0;
        while at < self.words.count() {
            let Some((marks, behind)) = self.marks(at) else {
                if self.words.at(at) == "setGlobalPrefix" && self.words.at(at + 1) == "(" {
                    self.global_prefix(at + 1);
                }
                if self.words.at(at) == "enableVersioning" && self.words.at(at + 1) == "(" {
                    let given = self.words.arguments(at + 1);
                    let by_header = given
                        .into_iter()
                        .flatten()
                        .any(|at| matches!(self.words.at(at), "HEADER" | "MEDIA_TYPE" | "CUSTOM"));
                    if !by_header {
                        self.parts.option("versioning", "*nest", "v");
                    }
                }
                if self.words.at(at) == "forRoutes" && self.words.at(at + 1) == "(" {
                    self.middleware(at);
                }
                if self.words.at(at) == "useGlobalGuards" && self.words.at(at + 1) == "(" {
                    self.global_guards(at + 1);
                }
                at += 1;
                continue;
            };
            self.marked(&marks, behind);
            at = behind.max(at + 1);
        }
    }

    /// `setGlobalPrefix('api', { exclude: ['health', { path: 'info', method: .. }] })`.
    fn global_prefix(&mut self, open: usize) {
        let given = self.words.arguments(open);
        let Some(prefix) = given.first() else { return };
        self.parts.own("*nest", &self.address(prefix));
        let Some(options) = given.get(1) else { return };
        for field in self.words.arguments(options.start) {
            if self.words.at(field.start) != "exclude" || self.words.at(field.start + 2) != "[" {
                continue;
            }
            for one in self.words.arguments(field.start + 2) {
                let path = match self.words.at(one.start) {
                    "{" => {
                        let fields = self.words.arguments(one.start).into_iter();
                        let mut path = fields.filter(|it| self.words.at(it.start) == "path");
                        path.next().map(|it| it.start + 2..it.end)
                    }
                    _ => Some(one),
                };
                if let Some(path) = path {
                    let path = self.address(&path);
                    self.parts.option("exclude", "*nest", &path);
                }
            }
        }
    }

    /// `version: '1'` of `@Controller({ .. })`, `@Version('1')`.
    fn version(&self, marks: &[Mark<'t>]) -> Option<String> {
        for mark in marks {
            let Some((_, value)) = mark.given.first() else {
                continue;
            };
            if mark.name == "Version" {
                return Some(self.address(value));
            }
            if mark.name == "Controller" && self.words.at(value.start) == "{" {
                let fields = self.words.arguments(value.start).into_iter();
                let mut version = fields.filter(|it| self.words.at(it.start) == "version");
                return version
                    .next()
                    .map(|it| self.address(&(it.start + 2..it.end)));
            }
        }
        None
    }

    /// The marks in front of one declaration, and the first token of the declaration.
    fn marks(&self, at: usize) -> Option<(Vec<Mark<'t>>, usize)> {
        let mut found = Vec::new();
        let mut at = at;
        loop {
            let words = &self.words;
            match self.file_type {
                FileType::CSharp | FileType::Php => {
                    let open = at + usize::from(words.at(at) == "#");
                    let php = self.file_type == FileType::Php;
                    if words.at(open) != "[" || php != (open > at) || !words.is_word(open + 1) {
                        break;
                    }
                    for part in words.arguments(open) {
                        found.extend(self.mark(part.start));
                    }
                    at = words.behind(open);
                }
                _ => {
                    if words.at(at) != "@"
                        || !words.is_word(at + 1)
                        || words.at(at + 1) == "interface"
                    {
                        break;
                    }
                    let mark = self.mark(at + 1)?;
                    let open = self.end_of_name(at + 1);
                    at = if words.at(open) == "(" {
                        words.behind(open)
                    } else {
                        open
                    };
                    found.push(mark);
                }
            }
        }
        (!found.is_empty()).then_some((found, at))
    }

    fn end_of_name(&self, at: usize) -> usize {
        let mut end = at;
        while matches!(self.words.at(end + 1), "." | "\\") && self.words.is_word(end + 2) {
            end += 2;
        }
        end + 1
    }

    fn mark(&self, at: usize) -> Option<Mark<'t>> {
        let words = &self.words;
        if !words.is_word(at) {
            return None;
        }
        let open = self.end_of_name(at);
        let mut given = Vec::new();
        if words.at(open) == "(" {
            for part in words.arguments(open) {
                let named = words.is_word(part.start)
                    && matches!(words.at(part.start + 1), "=" | ":")
                    && words.at(part.start + 2) != ":";
                given.push(match named {
                    true => (words.at(part.start), part.start + 2..part.end),
                    false => ("", part),
                });
            }
        }
        Some(Mark {
            name: words.at(open - 1),
            at,
            given,
        })
    }

    /// The text of a value; a constant as the resolver fills it in.
    fn address(&self, given: &Range<usize>) -> String {
        let mut text = String::new();
        let mut at = given.start;
        while at < given.end {
            let token = &self.words.tokens[at];
            if matches!(token.kind, Tok::Str | Tok::Rune | Tok::RawStr) {
                let word = self.words.at(at);
                text.push_str(word.trim_matches(['"', '\'', '`']));
                at += 1;
            } else if self.words.is_word(at) {
                let end = self.end_of_name(at);
                let path: String = (at..end).map(|at| self.words.at(at)).collect();
                text.push(CONSTANT);
                text.push_str(&path);
                text.push(CONSTANT);
                at = end;
            } else {
                at += 1;
            }
        }
        text
    }

    /// One or more values: `"/x"`, `{"/a", "/b"}`, `['a', 'b']`.
    fn addresses(&self, given: &Range<usize>) -> Vec<String> {
        if matches!(self.words.at(given.start), "{" | "[") {
            let list = self.words.arguments(given.start);
            return list.iter().map(|it| self.address(it)).collect();
        }
        vec![self.address(given)]
    }

    /// The addresses that a mark states.
    fn stated(&self, mark: &Mark<'t>, keys: &[&str]) -> Vec<String> {
        let known = mark.given.iter().find(|(name, _)| keys.contains(name));
        known.map_or(vec![String::new()], |(_, value)| {
            if self.words.at(value.start) == "{" && self.words.at(value.start + 2) == ":" {
                // `@Controller({ path: 'x', version: '1' })`
                let fields = self.words.arguments(value.start);
                let path = fields
                    .into_iter()
                    .find(|it| self.words.at(it.start) == "path");
                return path.map_or(vec![String::new()], |it| {
                    self.addresses(&(it.start + 2..it.end))
                });
            }
            self.addresses(value)
        })
    }

    fn named(&self, at: usize) -> Named {
        let end = self.end_of_name(at);
        Named {
            path: (at..end).map(|at| self.words.at(at)).collect(),
            scope: self.scopes.at(self.words.start(at)),
            line: self.words.line(at),
        }
    }

    /// The class or method that starts at a token.
    fn declared(&self, behind: usize) -> Option<(u32, bool)> {
        let symbol = |name: usize| {
            let line = self.words.line(name);
            let word = self.words.at(name);
            let mut known = (0_u32..).zip(&self.facts.symbols);
            known
                .find(|(_, it)| {
                    *it.name == *word
                        && (it.line..=it.end_line).contains(&line)
                        && it.kind() != SymKind::Op
                })
                .map(|(at, _)| at)
        };
        for at in behind..(behind + 60).min(self.words.count()) {
            match self.words.at(at) {
                "class" | "interface" | "object" | "record" | "enum"
                    if self.words.is_word(at + 1) =>
                {
                    return symbol(at + 1).map(|it| (it, true));
                }
                ";" | "{" | "}" | "=" => return None,
                "(" if self.words.is_word(at.checked_sub(1)?) => {
                    return symbol(at - 1).map(|it| (it, false));
                }
                // `show<T>(id: T)`
                _ => {}
            }
        }
        None
    }

    fn marked(&mut self, marks: &[Mark<'t>], behind: usize) {
        let Some((symbol, class)) = self.declared(behind) else {
            return;
        };
        if class {
            self.class(marks, symbol);
        } else {
            self.method(marks, symbol, behind);
        }
    }

    /// Guards that a mark names: `@UseGuards(A, B)`, `[Authorize]`, `@PreAuthorize("..")`.
    fn guards(&self, marks: &[Mark<'t>]) -> Vec<Named> {
        let mut found = Vec::new();
        for mark in marks {
            match mark.name {
                "UseGuards" | "UseInterceptors" => {
                    for (_, value) in &mark.given {
                        let start = value.start + usize::from(self.words.at(value.start) == "new");
                        if self.words.is_word(start) {
                            found.push(self.named(start));
                        }
                    }
                }
                "Authorize" | "PreAuthorize" | "Secured" | "RolesAllowed" | "IsGranted"
                | "ServiceFilter" | "TypeFilter" => {
                    found.push(Named {
                        path: mark.name.to_owned(),
                        scope: None,
                        line: self.words.line(mark.at),
                    });
                }
                _ => {}
            }
        }
        found
    }

    fn class(&mut self, marks: &[Mark<'t>], symbol: u32) {
        let own = &self.facts.symbols[symbol as usize];
        let (name, lines) = (own.name.to_string(), own.line..own.end_line);
        let holder = format!("class:{name}");
        let of = |names: &[&str]| marks.iter().find(|mark| names.contains(&mark.name));
        if let Some(mark) = of(&["Module"]) {
            self.module(mark);
            return;
        }
        let mut class = Class {
            router: None,
            guards: self.guards(marks),
            name: name.clone(),
            routed: true,
        };
        // A client sends the requests that its interface describes.
        let client = of(&[
            "FeignClient",
            "HttpExchange",
            "RegisterRestClient",
            "Client",
        ])
        .is_some();
        let handler = |method: &str, line: u32| Named {
            path: format!("{name}.{method}"),
            scope: None,
            line,
        };
        match self.file_type {
            FileType::TypeScript | FileType::JavaScript => {
                if let Some(mark) = of(&["Controller"]) {
                    let prefix = self.stated(mark, &[""]).swap_remove(0);
                    self.parts.own(&holder, &prefix);
                    self.parts.names(&holder, symbol);
                    if let Some(version) = self.version(marks) {
                        self.parts
                            .option("version", &holder, &format!("v{version}"));
                    }
                    self.parts.root("*nest");
                    class.router = Some(holder);
                }
            }
            FileType::CSharp => {
                let route = of(&["Route", "RoutePrefix"]);
                let controller = route.is_some()
                    || name.ends_with("Controller")
                    || of(&["ApiController"]).is_some();
                if controller {
                    if let Some(mark) = route {
                        let prefix = self.stated(mark, &["", "template"]).swap_remove(0);
                        self.parts.own(&holder, &self.replaced(&prefix, &name, ""));
                    }
                    #[cfg(feature = "lang-csharp")]
                    if let Some(above) = self.above(symbol).filter(|_| route.is_none()) {
                        self.parts.inherits(&holder, &above);
                    }
                    self.parts.root(&holder);
                    class.router = Some(holder);
                }
                // `abstract class ApiBase : ControllerBase`
                #[cfg(feature = "lang-csharp")]
                if let Some(mark) = route {
                    let template = self.stated(mark, &["", "template"]).swap_remove(0);
                    self.parts.template(symbol, &template);
                }
                class.routed = route.is_some();
            }
            FileType::Php => {
                if let Some(mark) = of(&["AsCommand"]) {
                    let text = self.stated(mark, &["name", ""]).swap_remove(0);
                    self.parts.root("console");
                    let line = lines.start;
                    let run = if self.has(symbol, "execute") {
                        "execute"
                    } else {
                        "__invoke"
                    };
                    self.operation(
                        "console",
                        "command",
                        &text,
                        handler(run, line),
                        Vec::new(),
                        lines,
                    );
                    return;
                }
                if let Some(mark) = of(&["Route"]) {
                    let prefix = self.stated(mark, &["path", ""]).swap_remove(0);
                    // A class that is called answers itself.
                    if self.has(symbol, "__invoke") {
                        self.parts.root("symfony");
                        for (verb, address) in self.verbs(marks, &name, "") {
                            let handler = handler("__invoke", lines.start);
                            let (guards, lines) = (class.guards.clone(), lines.start..lines.start);
                            self.operation("symfony", &verb, &address, handler, guards, lines);
                        }
                    }
                    self.parts.own(&holder, &prefix);
                }
                self.parts.root(&holder);
                class.router = Some(holder);
            }
            _ => {
                if let Some(mark) = of(&["ApplicationPath"]) {
                    let prefix = self.stated(mark, &["", "value"]).swap_remove(0);
                    self.parts.own("*jaxrs", &prefix);
                    return;
                }
                let filters = self.facts.symbols[symbol as usize]
                    .signature
                    .contains("ContainerRequestFilter");
                if of(&["Provider"]).is_some() && filters {
                    let filter = Named {
                        path: name,
                        scope: None,
                        line: lines.start,
                    };
                    self.parts.guard_all("*jaxrs", &filter);
                    return;
                }
                if let Some(mark) =
                    of(&["Command"]).filter(|mark| mark.given.iter().any(|(key, _)| *key == "name"))
                {
                    self.picocli(mark, symbol, &holder, lines);
                    return;
                }
                if let Some(mark) = of(&["Path"]) {
                    let prefix = self.stated(mark, &["", "value"]).swap_remove(0);
                    self.parts.own(&holder, &prefix);
                    self.parts.root("*jaxrs");
                    self.parts.mount("*jaxrs", "", &holder);
                } else {
                    let stated = if self.micronaut {
                        "Controller"
                    } else {
                        "RequestMapping"
                    };
                    if let Some(mark) = of(&[stated]) {
                        let prefix = self.stated(mark, &["", "value", "path"]).swap_remove(0);
                        self.parts.own(&holder, &prefix);
                    }
                    self.parts.root(&holder);
                }
                class.router = (!client).then_some(holder);
            }
        }
        self.classes.insert(symbol, class);
    }

    /// The class that a class of C# inherits: `class ItemsController : ApiBase`.
    #[cfg(feature = "lang-csharp")]
    fn above(&self, class: u32) -> Option<String> {
        let signature = &self.facts.symbols[class as usize].signature;
        let (_, above) = signature.rsplit_once(" : ")?;
        let name = above.split([',', ' ', '<']).next().unwrap_or("");
        (!name.is_empty()).then(|| name.to_owned())
    }

    fn has(&self, class: u32, method: &str) -> bool {
        let known = self.facts.symbols.iter();
        known
            .into_iter()
            .any(|it| it.parent == Some(class) && *it.name == *method)
    }

    /// `[controller]` and `[action]` of ASP.NET Core.
    fn replaced(&self, text: &str, class: &str, method: &str) -> String {
        let class = class.strip_suffix("Controller").unwrap_or(class);
        text.replace("[controller]", class)
            .replace("[action]", method)
    }

    /// `@Module({ controllers: [ArticleController] })`: what the application answers with.
    fn module(&mut self, mark: &Mark<'t>) {
        let Some((_, value)) = mark.given.first() else {
            return;
        };
        for field in self.words.arguments(value.start) {
            if self.words.at(field.start) != "controllers" || self.words.at(field.start + 2) != "["
            {
                continue;
            }
            for class in self.words.arguments(field.start + 2) {
                if self.words.is_word(class.start) {
                    let named = self.named(class.start);
                    self.parts.mount_named("*nest", "", &named);
                }
            }
        }
    }

    /// `consumer.apply(Auth, Log).forRoutes('articles', { path: 'users/:id', method: .. })`.
    fn middleware(&mut self, at: usize) {
        let words = &self.words;
        let Some(open) = (at.saturating_sub(60)..at)
            .rev()
            .find(|&at| words.at(at) == "apply")
            .map(|at| at + 1)
        else {
            return;
        };
        let guards: Vec<Named> = words
            .arguments(open)
            .into_iter()
            .filter(|it| words.is_word(it.start))
            .map(|it| self.named(it.start))
            .collect();
        // With its method in front if one is stated: `GET users/:id`.
        let mut below: Vec<String> = Vec::new();
        for given in self.words.arguments(at + 1) {
            if self.words.at(given.start) == "{" {
                let fields = self.words.arguments(given.start);
                let of = |name: &str| fields.iter().find(|it| self.words.at(it.start) == name);
                let verb = of("method").map(|it| self.words.at(it.end - 1));
                let verb = verb.filter(|verb| VERBS.contains(verb));
                below.extend(of("path").map(|it| {
                    let path = self.address(&(it.start + 2..it.end));
                    verb.map_or(path.clone(), |verb| format!("{verb} {path}"))
                }));
            } else if !self.words.is_word(given.start) {
                below.push(self.address(&given));
            }
        }
        for guard in &guards {
            for path in &below {
                let path = if matches!(path.as_str(), "*" | "(.*)" | "{*splat}") {
                    ""
                } else {
                    path
                };
                self.parts.guard_all_below("*nest", guard, path);
            }
        }
    }

    fn global_guards(&mut self, open: usize) {
        for given in self.words.arguments(open) {
            let start = given.start + usize::from(self.words.at(given.start) == "new");
            if self.words.is_word(start) {
                let named = self.named(start);
                self.parts.guard_all("*nest", &named);
            }
        }
    }

    /// `@Command(name = "x", subcommands = {A.class})`.
    fn picocli(&mut self, mark: &Mark<'t>, symbol: u32, holder: &str, lines: Range<u32>) {
        let name = self.stated(mark, &["name"]).swap_remove(0);
        self.parts.own(holder, &name);
        self.parts.names(holder, symbol);
        self.parts.either(holder);
        if let Some((_, value)) = mark.given.iter().find(|(key, _)| *key == "subcommands") {
            let list = match self.words.at(value.start) {
                "{" => self.words.arguments(value.start),
                _ => vec![value.clone()],
            };
            for it in list {
                let mut named = self.named(it.start);
                if let Some(class) = named.path.strip_suffix(".class") {
                    named.path = class.to_owned();
                }
                self.parts.mount_named(holder, "", &named);
            }
        }
        let class = self.facts.symbols[symbol as usize].name.to_string();
        let run = ["call", "run"]
            .into_iter()
            .find(|run| self.has(symbol, run));
        if let Some(run) = run {
            let handler = Named {
                path: format!("{class}.{run}"),
                scope: None,
                line: lines.start,
            };
            self.operation(holder, "command", "", handler, Vec::new(), lines);
        }
    }

    /// An operation that the method `handler` states, with the line where it starts.
    fn answer(
        &mut self,
        holder: &str,
        kind: &str,
        path: &str,
        handler: (u32, u32),
        guards: Vec<Named>,
        lines: Range<u32>,
    ) -> u32 {
        let made = Operation {
            kind,
            path,
            holder,
            handler: None,
            guards,
            note: String::new(),
            lines,
        };
        let symbol = self.parts.operation(self.facts, made);
        self.parts.direct(symbol, handler.0, handler.1);
        symbol
    }

    fn operation(
        &mut self,
        holder: &str,
        kind: &str,
        path: &str,
        handler: Named,
        guards: Vec<Named>,
        lines: Range<u32>,
    ) -> u32 {
        self.parts.operation(
            self.facts,
            Operation {
                kind,
                path,
                holder,
                handler: Some(handler),
                guards,
                note: String::new(),
                lines,
            },
        )
    }

    /// Verbs and addresses that the marks of a method state.
    fn verbs(&self, marks: &[Mark<'t>], class: &str, method: &str) -> Vec<(String, String)> {
        let mut found: Vec<(String, String)> = Vec::new();
        let path = marks.iter().find(|mark| mark.name == "Path");
        for mark in marks {
            let upper = mark.name.to_ascii_uppercase();
            let all = |verb: &str, keys: &[&str]| -> Vec<(String, String)> {
                self.stated(mark, keys)
                    .into_iter()
                    .map(|it| (verb.to_owned(), it))
                    .collect()
            };
            match self.file_type {
                FileType::TypeScript | FileType::JavaScript => {
                    if VERBS.contains(&upper.as_str()) && mark.name != upper {
                        found.extend(all(&upper, &[""]));
                    } else if mark.name == "All" {
                        found.extend(all("ANY", &[""]));
                    }
                }
                FileType::CSharp => {
                    let verb = upper
                        .strip_prefix("HTTP")
                        .filter(|verb| VERBS.contains(verb));
                    // `[HttpGet, Route("list")]`
                    let route = marks.iter().find(|mark| mark.name == "Route");
                    let bare = !mark
                        .given
                        .iter()
                        .any(|(key, _)| matches!(*key, "" | "template"));
                    if let Some((verb, route)) = verb.zip(route).filter(|_| bare) {
                        let templates = self.stated(route, &["", "template"]);
                        found.extend(templates.into_iter().map(|it| (verb.to_owned(), it)));
                    } else if let Some(verb) = verb {
                        found.extend(all(verb, &["", "template"]));
                    } else if mark.name == "Route"
                        && !marks.iter().any(|mark| mark.name.starts_with("Http"))
                    {
                        found.extend(all("ANY", &["", "template"]));
                    }
                }
                FileType::Php => {
                    if mark.name == "Route" {
                        let methods = mark.given.iter().find(|(key, _)| *key == "methods");
                        let verbs = methods
                            .map_or(vec!["ANY".to_owned()], |(_, value)| self.addresses(value));
                        for verb in verbs.iter().filter(|verb| *verb != "HEAD") {
                            found.extend(all(verb, &["path", ""]));
                        }
                    }
                }
                _ => {
                    if let Some(verb) = upper
                        .strip_suffix("MAPPING")
                        .filter(|verb| VERBS.contains(verb))
                    {
                        found.extend(all(verb, &["", "value", "path"]));
                    } else if mark.name == "RequestMapping" {
                        let methods = mark.given.iter().find(|(key, _)| *key == "method");
                        let verbs: Vec<String> =
                            methods.map_or(vec!["ANY".to_owned()], |(_, value)| {
                                let words = value.clone().map(|at| self.words.at(at));
                                words
                                    .filter(|word| VERBS.contains(word))
                                    .map(str::to_owned)
                                    .collect()
                            });
                        for verb in verbs {
                            found.extend(all(&verb, &["", "value", "path"]));
                        }
                    } else if self.micronaut
                        && VERBS.contains(&upper.as_str())
                        && mark.name != upper
                    {
                        found.extend(all(&upper, &["", "value", "uri"]));
                    } else if self.jaxrs && VERBS.contains(&mark.name) && mark.given.is_empty() {
                        // `@GET @Path("/{id}")` of JAX-RS
                        let address = path.map_or(String::new(), |path| {
                            self.stated(path, &["", "value"]).swap_remove(0)
                        });
                        found.push((mark.name.to_owned(), address));
                    }
                }
            }
        }
        for (_, address) in &mut found {
            *address = self.replaced(address, class, method);
        }
        found
    }

    fn method(&mut self, marks: &[Mark<'t>], symbol: u32, behind: usize) {
        let own = &self.facts.symbols[symbol as usize];
        let Some(parent) = own.parent else {
            return;
        };
        let method = own.name.to_string();
        let line = own.line;
        // A controller of Symfony or ASP.NET Core needs no mark of its own.
        let bare = matches!(self.file_type, FileType::Php | FileType::CSharp)
            && !self.classes.contains_key(&parent)
            && marks
                .iter()
                .any(|mark| mark.name == "Route" || mark.name.starts_with("Http"));
        if bare {
            self.class(&[], parent);
        }
        let class = self.classes.get(&parent).cloned().unwrap_or_else(|| Class {
            name: self.facts.symbols[parent as usize].name.to_string(),
            ..Class::default()
        });
        let at = self.words.line(behind);
        let first = marks.first().map_or(line, |mark| self.words.line(mark.at));
        let lines = first..line.max(first);
        // `@Command(name = "report") void report()` of picocli
        let command = marks.iter().find(|mark| {
            mark.name == "Command" && mark.given.iter().any(|(key, _)| *key == "name")
        });
        if let Some(mark) = command {
            let name = self.stated(mark, &["name"]).swap_remove(0);
            let holder = format!("class:{}", class.name);
            self.answer(&holder, "command", &name, (symbol, at), Vec::new(), lines);
            return;
        }
        // `@Scheduled(cron = "0 0 3 * * *")`, `@Cron('0 3 * * *')`
        for mark in marks
            .iter()
            .filter(|mark| matches!(mark.name, "Scheduled" | "Cron" | "Interval"))
        {
            let when: Vec<String> = mark
                .given
                .iter()
                .map(|(key, value)| {
                    let text = self.address(value).replace(CONSTANT, "");
                    let text = if text.is_empty() {
                        self.words.at(value.start).to_owned()
                    } else {
                        text
                    };
                    if matches!(*key, "" | "cron") {
                        text
                    } else {
                        format!("{key}={text}")
                    }
                })
                .collect();
            self.parts.root("schedule");
            self.answer(
                "schedule",
                "schedule",
                &when.join(" "),
                (symbol, at),
                Vec::new(),
                lines.clone(),
            );
        }
        // A resource that another one of JAX-RS leads to.
        let answers = self.jaxrs
            && marks
                .iter()
                .any(|mark| VERBS.contains(&mark.name) && mark.given.is_empty());
        let router = class.router.clone().or_else(|| {
            let known = self.classes.contains_key(&parent);
            (answers && !known).then(|| format!("class:{}", class.name))
        });
        let Some(router) = router else {
            return;
        };
        if answers && class.router.is_none() {
            self.parts.names(&router, parent);
        }
        if let Some(path) = marks
            .iter()
            .find(|mark| mark.name == "Path")
            .filter(|_| !answers)
        {
            // `@Path("/{id}/lines") LineResource lines()` leads on to the result.
            let prefix = self.stated(path, &["", "value"]).swap_remove(0);
            let signature = self.facts.symbols[symbol as usize].signature.to_string();
            let head = signature.split(&format!(" {method}(")).next().unwrap_or("");
            let result = head
                .rsplit(' ')
                .next()
                .unwrap_or("")
                .trim_matches(['<', '>']);
            let result = Named {
                path: result.to_owned(),
                scope: Some(symbol),
                line,
            };
            self.parts.mount_named(&router, &prefix, &result);
            return;
        }
        if marks.iter().any(|mark| mark.name == "NonAction") {
            return;
        }
        let open = marks
            .iter()
            .any(|mark| mark.name == "AllowAnonymous" || mark.name == "PermitAll");
        let mut guards = if open {
            Vec::new()
        } else {
            class.guards.clone()
        };
        guards.extend(self.guards(marks));
        let mut verbs = self.verbs(marks, &class.name, &method);
        verbs.dedup();
        for (verb, address) in verbs {
            // A template with `/` in front stands for the whole address in ASP.NET Core.
            let whole = self.file_type == FileType::CSharp && address.starts_with(['/', '~']);
            let holder = if whole {
                "aspnet".to_owned()
            } else {
                router.clone()
            };
            if whole {
                self.parts.root("aspnet");
            }
            let address = address.trim_start_matches('~');
            // Without any template the routes of the application say where it answers.
            let conventional = self.file_type == FileType::CSharp && address.is_empty();
            if conventional && !class.routed {
                let controller = class.name.strip_suffix("Controller").unwrap_or(&class.name);
                let path = format!("?/{controller}/{method}");
                self.answer(
                    &holder,
                    &verb,
                    &path,
                    (symbol, at),
                    guards.clone(),
                    lines.clone(),
                );
                continue;
            }
            let address = if address.starts_with('/') || address.is_empty() {
                address.to_owned()
            } else {
                format!("/{address}")
            };
            let made = self.answer(
                &holder,
                &verb,
                &address,
                (symbol, at),
                guards.clone(),
                lines.clone(),
            );
            if let Some(version) = self.version(marks) {
                self.parts
                    .option("version", &format!("op:{made}"), &format!("v{version}"));
            }
        }
    }
}
