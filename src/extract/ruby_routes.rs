//! What Ruby programs register: the routes of Rails with the filters of their controllers,
//! addresses of Sinatra, tasks of Rake, commands of Thor and jobs of Sidekiq
//! (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts, adopt};
use crate::domain::facts::{Facts, SymKind};
use std::ops::Range;

const VERBS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
/// Actions of a resource with their verb and whether they name one member.
const ACTIONS: [(&str, &str, &str, bool); 7] = [
    ("index", "GET", "", false),
    ("create", "POST", "", false),
    ("new", "GET", "/new", false),
    ("show", "GET", "", true),
    ("edit", "GET", "/edit", true),
    ("update", "PATCH", "", true),
    ("destroy", "DELETE", "", true),
];

pub(super) fn add(path: &str, source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    let rails = path.ends_with("config/routes.rb")
        || path.contains("config/routes/")
        || states(".routes.draw");
    let filters = states("before_action") || states("before_filter");
    let sinatra = states("Sinatra") || states("sinatra");
    let rake = path.ends_with("Rakefile") || path.ends_with(".rake");
    let thor = states("Thor");
    let sidekiq = states("Sidekiq")
        || states("perform_async")
        || states("perform_later")
        || states("perform_in")
        || states("ApplicationJob")
        || states("ActiveJob::Base");
    if !(rails || filters || sinatra || rake || thor || sidekiq) {
        return;
    }
    let tokens = Lexer::new_rb(source.as_bytes());
    let mut reader = Reader {
        words: Paired::new(source, tokens),
        scopes: Scopes::new(spans),
        parts: Parts::default(),
        facts,
    };
    if rails {
        reader.parts.root("routes");
        reader.routes(0..reader.words.count(), &Place::default());
    }
    if filters {
        reader.filters();
    }
    if sinatra && !rails {
        reader.sinatra();
    }
    if rake {
        reader.parts.root("rake");
        reader.parts.own("rake", "rake");
        reader.tasks(0..reader.words.count(), "");
    }
    if thor {
        reader.thor();
    }
    if sidekiq {
        reader.jobs();
    }
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

/// Where a statement of the routes stands.
#[derive(Clone, Default)]
struct Place {
    path: String,
    /// `Admin::` of a namespace.
    module: String,
    /// The controller of the resource around it.
    controller: String,
    /// The path of one member of the resource around it: `/photos/:id` for `member do`.
    member: String,
    /// The same for what stands inside of the resource: `/photos/:photo_id`.
    nested: String,
    /// What `get :feed` means here: `member`, `collection` or nothing.
    on: &'static str,
}

impl Place {
    /// Below which path a statement without `on:` answers.
    fn inside(&self) -> &str {
        match self.nested.is_empty() {
            true => &self.path,
            false => &self.nested,
        }
    }
}

struct Reader<'t, 'f> {
    words: Paired<'t>,
    scopes: Scopes<'f>,
    parts: Parts,
    facts: &'f mut Facts,
}

/// `only: [:show]`, `'a' => 'b'`.
struct Given<'t> {
    key: &'t str,
    value: Range<usize>,
}

impl<'t> Reader<'t, '_> {
    fn is_end(&self, at: usize) -> bool {
        at >= self.words.count() || matches!(self.words.at(at), "\n" | ";")
    }

    fn starts(&self, at: usize) -> bool {
        self.words.is_word(at)
            && (at == 0
                || self.is_end(at - 1)
                || matches!(self.words.at(at - 1), "do" | "|" | "{" | "then" | "else"))
    }

    /// The text of a string or a symbol, and the token behind it.
    fn text(&self, at: usize) -> Option<(&'t str, usize)> {
        let token: &Token = self.words.tokens.get(at)?;
        if matches!(token.kind, Tok::Str | Tok::RawStr | Tok::Rune) {
            let text = self.words.at(at).trim_matches(['"', '\'']);
            return (!text.contains("#{")).then_some((text, at + 1));
        }
        if self.words.at(at) == ":" && self.words.is_word(at + 1) {
            return Some((self.words.at(at + 1), at + 2));
        }
        self.words
            .at(at)
            .strip_prefix(':')
            .filter(|text| !text.is_empty())
            .map(|text| (text, at + 1))
    }

    /// The end of the statement at `at` without its block, and the block.
    fn statement(&self, at: usize) -> (usize, Option<Range<usize>>) {
        let mut end = at;
        while !self.is_end(end) {
            match self.words.at(end) {
                "(" | "[" => end = self.words.behind(end),
                "do" => return (end, Some(end + 1..self.block_end(end))),
                "{" if end > at
                    && !matches!(self.words.at(end - 1), "," | "=>" | ":" | "(" | ">") =>
                {
                    return (end, Some(end + 1..self.words.behind(end)));
                }
                "{" => end = self.words.behind(end),
                // A list goes on behind its comma.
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

    /// Behind the `end` of the `do` at `at`.
    fn block_end(&self, at: usize) -> usize {
        let mut depth = 0_usize;
        for next in at..self.words.count() {
            let opens = matches!(
                self.words.at(next),
                "do" | "def" | "class" | "module" | "begin" | "case"
            ) && self.words.before(next, 1) != "."
                || matches!(self.words.at(next), "if" | "unless" | "while" | "until")
                    && self.starts(next);
            if opens && !(self.words.at(next) == "do" && next != at && self.loops(next)) {
                depth += 1;
            } else if self.words.at(next) == "end" && self.words.before(next, 1) != "." {
                depth -= 1;
                if depth == 0 {
                    return next + 1;
                }
            }
        }
        self.words.count()
    }

    /// `while x do`: the `do` opens nothing new.
    fn loops(&self, at: usize) -> bool {
        (0..at)
            .rev()
            .take_while(|&at| !self.is_end(at))
            .any(|at| matches!(self.words.at(at), "while" | "until") && self.starts(at))
    }

    /// The arguments of the statement between two tokens.
    fn given(&self, from: usize, end: usize) -> Vec<Given<'t>> {
        let from = from + usize::from(self.words.at(from) == "(");
        let end = if from > 0 && self.words.at(from - 1) == "(" {
            self.words.behind(from - 1).saturating_sub(1)
        } else {
            end
        };
        self.words
            .parts(from..end.max(from))
            .into_iter()
            .filter_map(|part| {
                let start = part.clone().find(|&at| !self.is_end(at))?;
                let part = start..part.end;
                // `only: [..]`
                if self.words.is_word(start)
                    && self.words.at(start + 1) == ":"
                    && start + 2 <= part.end
                {
                    return Some(Given {
                        key: self.words.at(start),
                        value: start + 2..part.end,
                    });
                }
                // `:only => [..]`, `'path' => 'c#m'`
                if let Some((key, behind)) = self.text(start)
                    && (self.words.at(behind) == "=>"
                        || self.words.at(behind) == "=" && self.words.at(behind + 1) == ">")
                {
                    let value = behind + if self.words.at(behind) == "=>" { 1 } else { 2 };
                    return Some(Given {
                        key,
                        value: value..part.end,
                    });
                }
                Some(Given {
                    key: "",
                    value: part,
                })
            })
            .collect()
    }

    fn texts(&self, range: Range<usize>) -> Vec<&'t str> {
        let mut found = Vec::new();
        let mut at = range.start;
        while at < range.end {
            match self.text(at) {
                Some((text, behind)) => {
                    // `%i[show index]`
                    let inner = text.strip_prefix('%').map_or(text, |list| {
                        let list = list.trim_start_matches(|ch: char| ch.is_ascii_alphabetic());
                        let mut letters = list.chars();
                        letters.next();
                        letters.next_back();
                        letters.as_str()
                    });
                    found.extend(inner.split_whitespace());
                    at = behind;
                }
                None => at += 1,
            }
        }
        found
    }

    fn routes(&mut self, range: Range<usize>, place: &Place) {
        let mut at = range.start;
        while at < range.end {
            if !self.starts(at) {
                at += 1;
                continue;
            }
            let word = self.words.at(at);
            let (end, block) = self.statement(at);
            let given = self.given(at + 1, end);
            let of = |key: &str| {
                given
                    .iter()
                    .find(|it| it.key == key)
                    .map(|it| it.value.clone())
            };
            let text_of = |key: &str| {
                of(key)
                    .and_then(|value| self.text(value.start))
                    .map(|(text, _)| text)
            };
            let first = given
                .first()
                .filter(|it| it.key.is_empty())
                .and_then(|it| self.text(it.value.start))
                .map(|(text, _)| text);
            let line = self.words.line(at);
            let lines = line..line;
            match word {
                "root" => {
                    if let Some(target) = first.or_else(|| text_of("to")) {
                        self.route("GET", &format!("{}/", place.path), target, place, lines);
                    }
                }
                "resources" | "resource" => {
                    let names: Vec<&str> = given
                        .iter()
                        .filter(|it| it.key.is_empty())
                        .filter_map(|it| self.text(it.value.start))
                        .map(|(text, _)| text)
                        .collect();
                    for name in names {
                        let inner = self.resource(word == "resource", name, &given, place, line);
                        if let Some(block) = block.clone() {
                            self.routes(block, &inner);
                        }
                    }
                    at = block.map_or(end, |block| block.end).max(at + 1);
                    continue;
                }
                "namespace" | "scope" => {
                    let mut inner = place.clone();
                    let path = text_of("path").or(first).unwrap_or("");
                    inner.path = place.inside().to_owned();
                    inner.nested.clear();
                    if !path.is_empty() {
                        inner.path = format!("{}/{}", inner.path, path.trim_matches('/'));
                    }
                    let module = if word == "namespace" { first } else { None };
                    if let Some(module) = text_of("module").or(module) {
                        inner.module = format!("{}{}::", place.module, camel(module));
                    }
                    if let Some(controller) = text_of("controller") {
                        inner.controller = controller.to_owned();
                    }
                    inner.on = "";
                    if let Some(block) = block.clone() {
                        self.routes(block.clone(), &inner);
                        at = block.end;
                        continue;
                    }
                }
                "member" | "collection" => {
                    let mut inner = place.clone();
                    inner.on = if word == "member" {
                        "member"
                    } else {
                        "collection"
                    };
                    if let Some(block) = block.clone() {
                        self.routes(block.clone(), &inner);
                        at = block.end;
                        continue;
                    }
                }
                verb if VERBS.contains(&verb) || verb == "match" => {
                    self.verb(verb, &given, place, lines)
                }
                _ => {
                    // `Rails.application.routes.draw do`, `constraints(..) do`
                    if let Some(block) = block {
                        at = block.start;
                        continue;
                    }
                }
            }
            at = end.max(at + 1);
        }
    }

    /// `get "a/b", to: "c#m"`, `get :feed, on: :collection`, `get "x" => "c#m"`.
    fn verb(&mut self, verb: &str, given: &[Given<'t>], place: &Place, lines: Range<u32>) {
        let of = |key: &str| {
            given
                .iter()
                .find(|it| it.key == key)
                .map(|it| it.value.clone())
        };
        let text_of = |key: &str| {
            of(key)
                .and_then(|value| self.text(value.start))
                .map(|(text, _)| text)
        };
        let Some(first) = given.first() else { return };
        let plain = first.key.is_empty();
        let path = match plain {
            true => self.text(first.value.start).map(|(text, _)| text),
            false => Some(first.key),
        };
        let Some(path) = path else { return };
        let target = if plain {
            text_of("to")
        } else {
            self.text(first.value.start).map(|(text, _)| text)
        };
        let on = text_of("on").unwrap_or(place.on);
        let base = match on {
            "member" => place.member.as_str(),
            "collection" => &place.path,
            _ => place.inside(),
        };
        let action = text_of("action")
            .unwrap_or(path)
            .trim_matches('/')
            .replace('-', "_");
        let controller = text_of("controller").unwrap_or(&place.controller);
        let target = match target {
            Some(target) if target.contains('#') => target.to_owned(),
            Some(target) => format!("{controller}#{target}"),
            // `get "home/index"` names controller and action.
            None if controller.is_empty() => match path.trim_matches('/').rsplit_once('/') {
                Some((controller, action)) => format!("{controller}#{action}"),
                None => return,
            },
            None => format!("{controller}#{action}"),
        };
        let verbs = match (verb, of("via")) {
            ("match", Some(via)) => self
                .texts(via)
                .iter()
                .map(|verb| match *verb {
                    "all" => "ANY".to_owned(),
                    verb => verb.to_ascii_uppercase(),
                })
                .collect(),
            ("match", None) => vec!["ANY".to_owned()],
            (verb, _) => vec![verb.to_ascii_uppercase()],
        };
        let address = format!("{base}/{}", path.trim_start_matches('/'));
        for verb in verbs {
            self.route(&verb, &address, &target, place, lines.clone());
        }
    }

    /// The seven actions of a resource; returns the place of its block.
    fn resource(
        &mut self,
        single: bool,
        name: &str,
        given: &[Given<'t>],
        place: &Place,
        line: u32,
    ) -> Place {
        let of = |key: &str| {
            given
                .iter()
                .find(|it| it.key == key)
                .map(|it| it.value.clone())
        };
        let text_of = |key: &str| {
            of(key)
                .and_then(|value| self.text(value.start))
                .map(|(text, _)| text)
        };
        let only = of("only").map(|value| self.texts(value));
        let except = of("except").map_or(Vec::new(), |value| self.texts(value));
        let segment = text_of("path").unwrap_or(name).trim_matches('/');
        let controller = text_of("controller").map_or_else(
            || {
                if single {
                    plural(name)
                } else {
                    name.to_owned()
                }
            },
            str::to_owned,
        );
        let parameter = text_of("param").unwrap_or("id");
        // Inside of another resource it answers below one member of that.
        let outer = place.inside();
        let base = format!("{outer}/{segment}");
        let member = if single {
            base.clone()
        } else {
            format!("{base}/:{parameter}")
        };
        let mut own = place.clone();
        if let Some(module) = text_of("module") {
            own.module = format!("{}{}::", place.module, camel(module));
        }
        for (action, verb, rest, one) in ACTIONS {
            let listed = only.as_ref().is_none_or(|only| only.contains(&action));
            if !listed || except.contains(&action) || single && action == "index" {
                continue;
            }
            let path = if one { &member } else { &base };
            let target = format!("{controller}#{action}");
            self.route(verb, &format!("{path}{rest}"), &target, &own, line..line);
        }
        Place {
            path: base.clone(),
            member,
            nested: match single {
                true => base,
                false => format!("{base}/:{}_{parameter}", singular(name)),
            },
            controller,
            module: own.module,
            on: "",
        }
    }

    /// `articles#show` below a module: `Admin::ArticlesController.show`.
    fn route(&mut self, verb: &str, address: &str, target: &str, place: &Place, lines: Range<u32>) {
        let Some((controller, action)) = target.split_once('#') else {
            return;
        };
        let class = format!("{}{}Controller", place.module, camel(controller));
        let handler = Named {
            path: format!("{class}.{action}"),
            scope: None,
            line: lines.start,
        };
        let address = if address.is_empty() { "/" } else { address };
        self.parts.member(
            self.facts,
            Operation {
                kind: verb,
                path: address,
                holder: "routes",
                handler: Some(handler),
                guards: Vec::new(),
                note: String::new(),
                lines,
            },
        );
    }

    fn class_around(&self, at: usize) -> Option<u32> {
        let mut scope = self.scopes.at(self.words.start(at));
        while let Some(symbol) = scope {
            let around = &self.facts.symbols[symbol as usize];
            if around.kind().is_type() || matches!(around.kind(), SymKind::Mod | SymKind::Trait) {
                return scope;
            }
            scope = around.parent;
        }
        None
    }

    /// `before_action :authenticate!, except: [:show]`.
    fn filters(&mut self) {
        for at in 0..self.words.count() {
            let word = self.words.at(at);
            let skips = matches!(word, "skip_before_action" | "skip_before_filter");
            let adds = matches!(
                word,
                "before_action" | "before_filter" | "prepend_before_action"
            );
            if !(skips || adds) || !self.starts(at) {
                continue;
            }
            let Some(class) = self.class_around(at) else {
                continue;
            };
            let (end, _) = self.statement(at);
            let given = self.given(at + 1, end);
            let of = |key: &str| {
                let value = given
                    .iter()
                    .find(|it| it.key == key)
                    .map(|it| it.value.clone());
                value.map_or(String::new(), |value| self.texts(value).join(","))
            };
            let (only, except) = (of("only"), of("except"));
            let names: Vec<&str> = given
                .iter()
                .filter(|it| it.key.is_empty())
                .filter_map(|it| self.text(it.value.start))
                .map(|(text, _)| text)
                .collect();
            for name in names {
                self.parts.filter(class, name, skips, &only, &except);
            }
        }
    }

    /// The first argument of a statement: `get '/x' do`, `get('/x') { .. }`.
    fn first(&self, at: usize) -> Option<(&'t str, usize)> {
        self.text(at + 1 + usize::from(self.words.at(at + 1) == "("))
    }

    /// `get '/orders/:id' do .. end` in an application of Sinatra.
    fn sinatra(&mut self) {
        let modular = self
            .facts
            .symbols
            .iter()
            .any(|it| it.signature.contains("Sinatra::"));
        let mut at = 0;
        // `namespace '/api' do` with its end.
        let mut spaces: Vec<(usize, String)> = Vec::new();
        while at < self.words.count() {
            spaces.retain(|(end, _)| at < *end);
            if self.starts(at)
                && self.words.at(at) == "namespace"
                && let (_, Some(block)) = self.statement(at)
                && let Some((path, _)) = self.first(at)
            {
                let above = spaces.last().map_or("", |(_, path)| path.as_str());
                spaces.push((block.end, format!("{above}/{}", path.trim_matches('/'))));
                at = block.start;
                continue;
            }
            if !self.starts(at) || !VERBS.contains(&self.words.at(at)) {
                at += 1;
                continue;
            }
            let class = self.class_around(at);
            let own = class.is_none_or(|class| {
                self.facts.symbols[class as usize]
                    .signature
                    .contains("Sinatra::")
            });
            let (end, block) = self.statement(at);
            if let (Some((path, _)), Some(block), true) =
                (self.first(at), block, own && (class.is_some() || !modular))
            {
                let holder = class.map_or("app".to_owned(), |class| format!("class:{class}"));
                self.parts.either(&holder);
                let verb = self.words.at(at).to_ascii_uppercase();
                let above = spaces.last().map_or("", |(_, path)| path.as_str());
                let path = format!("{above}{path}");
                self.block(&holder, &verb, &path, at, block.clone());
                at = block.end;
                continue;
            }
            at = end.max(at + 1);
        }
    }

    /// An operation whose code stands in its block.
    fn block(&mut self, holder: &str, kind: &str, path: &str, at: usize, block: Range<usize>) {
        let around = self.scopes.at(self.words.start(at));
        let last = block.end.min(self.words.count()).saturating_sub(1);
        let lines = self.words.line(at)..self.words.line(last);
        let symbol = self.parts.operation(
            self.facts,
            Operation {
                kind,
                path,
                holder,
                handler: None,
                guards: Vec::new(),
                note: String::new(),
                lines,
            },
        );
        let body = self.words.start(block.start.min(last)) as u32..self.words.tokens[last].end;
        adopt(self.facts, symbol, body, around);
    }

    /// `namespace :db do`, `task :clean, [:days] => :connect do`.
    fn tasks(&mut self, range: Range<usize>, space: &str) {
        let mut at = range.start;
        while at < range.end {
            if !self.starts(at) {
                at += 1;
                continue;
            }
            let (end, block) = self.statement(at);
            let open = at + 1 + usize::from(self.words.at(at + 1) == "(");
            // `clean: :connect` names the task by its key.
            let key = (self.words.is_word(open) && self.words.at(open + 1) == ":")
                .then(|| self.words.at(open));
            let name = self.text(open).map(|(text, _)| text).or(key);
            match (self.words.at(at), name, block) {
                ("namespace", Some(name), Some(block)) => {
                    self.tasks(block.clone(), &format!("{space}{name}:"));
                    at = block.end;
                }
                ("task" | "multitask", Some(name), Some(block)) => {
                    self.block(
                        "rake",
                        "command",
                        &format!("{space}{name}"),
                        at,
                        block.clone(),
                    );
                    at = block.end;
                }
                _ => at = end.max(at + 1),
            }
        }
    }

    /// `class Tasks < Thor`: `desc` in front of a method makes it a command.
    fn thor(&mut self) {
        for at in 0..self.words.count() {
            // `Shop.start(ARGV)`
            if self.words.at(at) == "start"
                && self.words.before(at, 1) == "."
                && self.words.is_word(at.saturating_sub(2))
            {
                self.parts.root(&format!("@{}", self.words.at(at - 2)));
            }
            let word = self.words.at(at);
            if !matches!(word, "desc" | "subcommand") || !self.starts(at) {
                continue;
            }
            let Some(class) = self.class_around(at) else {
                continue;
            };
            let own = &self.facts.symbols[class as usize];
            if !own.signature.contains("Thor") {
                continue;
            }
            let class_name = own.name.to_string();
            let holder = format!("class:{class}");
            self.parts.names(&holder, class);
            let (end, _) = self.statement(at);
            if word == "subcommand" {
                let given = self.given(at + 1, end);
                if let [name, child, ..] = given.as_slice()
                    && let Some((name, _)) = self.text(name.value.start)
                    && self.words.is_word(child.value.start)
                {
                    let path = child
                        .value
                        .clone()
                        .map(|at| self.words.at(at))
                        .collect::<String>();
                    let named = Named {
                        path,
                        scope: Some(class),
                        line: self.words.line(at),
                    };
                    self.parts.mount_named(&holder, name, &named);
                }
                continue;
            }
            let mut next = end;
            while next < self.words.count()
                && (self.is_end(next)
                    || !matches!(self.words.at(next), "def" | "desc" | "end" | "subcommand"))
            {
                next += 1;
            }
            if self.words.at(next) != "def" {
                continue;
            }
            let method = self.words.at(next + 1);
            let line = self.words.line(at);
            let handler = Named {
                path: format!("{class_name}.{method}"),
                scope: None,
                line: self.words.line(next),
            };
            self.parts.member(
                self.facts,
                Operation {
                    kind: "command",
                    path: &method.replace('_', "-"),
                    holder: &holder,
                    handler: Some(handler),
                    guards: Vec::new(),
                    note: String::new(),
                    lines: line..self.words.line(next),
                },
            );
        }
    }

    /// `include Sidekiq::Job`, `HardJob.perform_async(3)`.
    fn jobs(&mut self) {
        for at in 0..self.words.count() {
            let word = self.words.at(at);
            let worker = matches!(self.words.at(at + 4), "Job" | "Worker")
                || matches!(self.words.at(at + 3), "Job" | "Worker");
            if word == "include"
                && self.starts(at)
                && self.words.at(at + 1) == "Sidekiq"
                && worker
                && let Some(class) = self.class_around(at)
            {
                self.job(class);
            }
            if matches!(
                word,
                "perform_async" | "perform_later" | "perform_in" | "perform_at"
            ) && self.words.before(at, 1) == "."
            {
                let end = at.saturating_sub(2);
                let mut start = end;
                // `Billing::SyncJob`
                loop {
                    let sign = start.saturating_sub(1);
                    let first = match self.words.at(sign) {
                        "::" => sign,
                        ":" if self.words.before(sign, 1) == ":" => sign - 1,
                        _ => break,
                    };
                    let Some(name) = first.checked_sub(1).filter(|&at| self.words.is_word(at))
                    else {
                        break;
                    };
                    start = name;
                }
                if self.words.is_word(end) {
                    let class: String = (start..=end).map(|at| self.words.at(at)).collect();
                    let scope = self.scopes.at(self.words.start(at));
                    self.parts
                        .raise(&format!("job {class}"), scope, self.words.line(at));
                }
            }
        }
        // `class SendMail < ApplicationJob` of Active Job
        let jobs: Vec<u32> = (0_u32..)
            .zip(&self.facts.symbols)
            .filter(|(_, it)| {
                it.kind().is_type()
                    && (it.signature.ends_with("ApplicationJob")
                        || it.signature.contains("ActiveJob::Base"))
            })
            .map(|(symbol, _)| symbol)
            .collect();
        for class in jobs {
            self.job(class);
        }
    }

    /// A class that performs; a base of the project does not.
    fn job(&mut self, class: u32) {
        let symbols = &self.facts.symbols;
        let performs = symbols
            .iter()
            .any(|it| it.parent == Some(class) && *it.name == *"perform");
        if !performs {
            return;
        }
        let line = symbols[class as usize].line;
        let mut names = Vec::new();
        let mut around = Some(class);
        while let Some(symbol) = around {
            names.push(symbols[symbol as usize].name.to_string());
            around = symbols[symbol as usize].parent;
        }
        names.reverse();
        let class = &names.join("::");
        self.parts.root("jobs");
        let handler = Named {
            path: format!("{class}.perform"),
            scope: None,
            line,
        };
        self.parts.member(
            self.facts,
            Operation {
                kind: "job",
                path: class,
                holder: "jobs",
                handler: Some(handler),
                guards: Vec::new(),
                note: String::new(),
                lines: line..line,
            },
        );
    }
}

/// `Admin::Users` of `admin/users`.
fn camel(name: &str) -> String {
    let mut made = String::new();
    for (at, part) in name.split('/').enumerate() {
        if at > 0 {
            made.push_str("::");
        }
        for word in part.split(['_', '-']) {
            let mut letters = word.chars();
            made.extend(letters.next().into_iter().flat_map(char::to_uppercase));
            made.push_str(letters.as_str());
        }
    }
    made
}

/// `article` of `articles`, `category` of `categories`.
fn singular(name: &str) -> String {
    if let Some(stem) = name.strip_suffix("ies") {
        return format!("{stem}y");
    }
    for ending in ["sses", "shes", "ches", "xes"] {
        if name.ends_with(ending) {
            return name[..name.len() - 2].to_owned();
        }
    }
    let plural = name.ends_with('s') && !name.ends_with("ss");
    name[..name.len() - usize::from(plural)].to_owned()
}

fn plural(name: &str) -> String {
    let vowel = |ch: char| matches!(ch, 'a' | 'e' | 'i' | 'o' | 'u');
    if let Some(stem) = name.strip_suffix('y').filter(|stem| !stem.ends_with(vowel)) {
        return format!("{stem}ies");
    }
    if ["s", "x", "ch", "sh"]
        .iter()
        .any(|ending| name.ends_with(ending))
    {
        return format!("{name}es");
    }
    format!("{name}s")
}
