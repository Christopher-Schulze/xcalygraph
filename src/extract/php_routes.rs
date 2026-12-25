//! What PHP programs register: addresses with Laravel and Slim, hooks, shortcodes and REST routes
//! of WordPress, commands and schedules of Laravel (`src/extract/registrations.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok};
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts, adopt};
use crate::domain::facts::Facts;
use std::ops::Range;

const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "options", "any"];
/// Words one of which stands in each file that registers something.
const SIGNALS: [&str; 9] = [
    "Route::",
    "Schedule",
    "$signature",
    "Slim",
    "add_action",
    "add_filter",
    "register_rest_route",
    "add_shortcode",
    "do_action",
];
/// Methods of a resource controller with their verb and what follows the name.
const RESOURCE: [(&str, &str, &str); 7] = [
    ("index", "GET", ""),
    ("create", "GET", "/create"),
    ("store", "POST", ""),
    ("show", "GET", "/{}"),
    ("edit", "GET", "/{}/edit"),
    ("update", "PUT", "/{}"),
    ("destroy", "DELETE", "/{}"),
];
/// The same of the one resource that a name means: `Route::singleton('profile', ..)`.
const SINGLETON: [(&str, &str, &str); 6] = [
    ("create", "GET", "/create"),
    ("store", "POST", ""),
    ("show", "GET", ""),
    ("edit", "GET", "/edit"),
    ("update", "PUT", ""),
    ("destroy", "DELETE", ""),
];

pub(super) fn add(path: &str, source: &str, spans: &Spans, facts: &mut Facts) {
    let states = |word: &str| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some();
    if !SIGNALS.iter().any(|word| states(word)) && !states("apply_filters") {
        return;
    }
    let blanked = without_comments(source);
    let source = blanked.as_str();
    let mut reader = Reader {
        words: Paired::new(source, Lexer::new(source.as_bytes())),
        scopes: Scopes::new(spans),
        routers: Vec::new(),
        parts: Parts::default(),
        facts,
        made: 0,
    };
    let laravel = path.starts_with("routes/") || path.contains("/routes/");
    if laravel && states("Route::") {
        reader.parts.root("routes");
        // `routes/api.php` answers below `/api` unless the application says otherwise.
        if path.ends_with("routes/api.php") {
            reader.parts.own("routes", "api");
        }
        reader.routes(0..reader.words.count(), "routes", None);
    }
    if states("Slim") {
        reader.slim();
    }
    reader.calls(states("$signature"));
    let Reader { parts, .. } = reader;
    parts.store(facts);
}

struct Reader<'t, 'f> {
    words: Paired<'t>,
    scopes: Scopes<'f>,
    /// Variables of Slim with the tokens in which they mean their router.
    routers: Vec<(&'t str, Range<usize>, String)>,
    parts: Parts,
    facts: &'f mut Facts,
    made: usize,
}

/// `->middleware('auth')`: name and bracket of a call behind another one.
struct Link<'t> {
    name: &'t str,
    open: usize,
}

impl<'t> Reader<'t, '_> {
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
        matches!(token.kind, Tok::Str | Tok::Rune | Tok::RawStr)
            .then(|| text.trim_matches(['"', '\'']))
    }

    /// `A\B\C` from its first word, and the token behind it.
    fn class(&self, at: usize) -> (String, usize) {
        let mut end = at;
        while self.words.at(end + 1) == "\\" && self.words.is_word(end + 2) {
            end += 2;
        }
        ((at..=end).map(|at| self.words.at(at)).collect(), end + 1)
    }

    fn named(&self, path: String, at: usize) -> Named {
        Named {
            path,
            scope: self.scopes.at(self.words.start(at)),
            line: self.words.line(at),
        }
    }

    /// `C::class`.
    fn class_of(&self, given: &Range<usize>) -> Option<String> {
        let start = given.start + usize::from(self.words.at(given.start) == "\\");
        if !self.words.is_word(start) {
            return None;
        }
        let (class, behind) = self.class(start);
        (self.words.at(behind) == ":" && self.words.at(behind + 2) == "class").then_some(class)
    }

    fn is_code(&self, given: &Range<usize>) -> bool {
        let first = self.words.at(given.start);
        let first = if first == "static" {
            self.words.at(given.start + 1)
        } else {
            first
        };
        matches!(first, "function" | "fn")
    }

    /// The function that answers: `[C::class, 'show']`, `C::class`, `'C@show'`, `'shop_boot'`,
    /// `array( $this, 'boot' )`.
    fn handler(&self, given: &Range<usize>, controller: Option<&str>) -> Option<Named> {
        let start = given.start;
        if self.is_code(given) {
            return None;
        }
        let list = match self.words.at(start) {
            "[" => Some(self.words.arguments(start)),
            "array" => Some(self.words.arguments(start + 1)),
            _ => None,
        };
        if let Some(list) = list {
            let [holder, method] = list.as_slice() else {
                return None;
            };
            let method = self.text(method)?;
            let class = match self.words.at(holder.start) {
                // `$this`, `self::class`, `__CLASS__`
                "$" if self.words.at(holder.start + 1) == "this" => self.own_class(start)?,
                "self" | "static" | "__CLASS__" => self.own_class(start)?,
                _ => self.class_of(holder).or_else(|| {
                    self.text(holder)
                        .map(|text| text.trim_start_matches('\\').to_owned())
                })?,
            };
            return Some(self.named(format!("{class}.{method}"), start));
        }
        if let Some(class) = self.class_of(given) {
            // `Orders::class . ':show'` of Slim
            let method = (given.start..given.end)
                .find_map(|at| self.text(&(at..at + 1)))
                .map_or("__invoke", |text| text.trim_start_matches(':'));
            return Some(self.named(format!("{class}.{method}"), start));
        }
        let text = self.text(given)?;
        if let Some((class, method)) = text.split_once(['@', ':']) {
            let class = class
                .trim_start_matches('\\')
                .rsplit('\\')
                .next()
                .unwrap_or(class);
            return Some(self.named(format!("{class}.{}", method.trim_start_matches(':')), start));
        }
        let path = controller.map_or_else(|| text.to_owned(), |class| format!("{class}.{text}"));
        Some(self.named(path, start))
    }

    /// The class around a token.
    fn own_class(&self, at: usize) -> Option<String> {
        let mut scope = self.scopes.at(self.words.start(at));
        while let Some(symbol) = scope {
            let around = &self.facts.symbols[symbol as usize];
            if around.kind().is_type() {
                return Some(around.name.to_string());
            }
            scope = around.parent;
        }
        None
    }

    /// `->name('x')->middleware(..)` from the token behind a call on, and where it ends.
    fn links(&self, at: usize) -> (Vec<Link<'t>>, usize) {
        let mut found = Vec::new();
        let mut at = at;
        while self.words.at(at) == "-"
            && self.words.at(at + 1) == ">"
            && self.words.at(at + 3) == "("
        {
            found.push(Link {
                name: self.words.at(at + 2),
                open: at + 3,
            });
            at = self.words.behind(at + 3);
        }
        (found, at)
    }

    /// `'auth'`, `Admin::class`, `['auth', Admin::class]`.
    fn guards(&self, given: &[Range<usize>]) -> Vec<Named> {
        let mut found = Vec::new();
        for it in given {
            if self.words.at(it.start) == "[" {
                let mut at = it.start + 1;
                while at < it.end {
                    let one = at..at + 1;
                    let class = self.class_of(&(at..it.end));
                    if self.text(&one).is_some() {
                        found.extend(self.guards(&[one]));
                    } else if let Some(class) = class {
                        found.push(self.named(class, at));
                        while at < it.end && self.words.at(at) != "," {
                            at += 1;
                        }
                    }
                    at += 1;
                }
            } else if let Some(class) = self.class_of(it) {
                found.push(self.named(class, it.start));
            } else if let Some(text) = self.text(it) {
                // A name of the configuration, no symbol.
                found.push(self.named(format!("'{text}"), it.start));
            }
        }
        found
    }

    /// Declares an operation with the function that `handler` names or holds.
    fn operation(
        &mut self,
        made: Operation<'_>,
        handler: &Range<usize>,
        controller: Option<&str>,
        call: Range<usize>,
    ) {
        let named = self.handler(handler, controller);
        let around = self.scopes.at(self.words.start(call.start));
        let lines = self.words.line(call.start)..self.words.line(call.end - 1);
        let made = Operation {
            handler: named,
            lines,
            ..made
        };
        let symbol = self.parts.operation(self.facts, made);
        if self.is_code(handler) {
            let body =
                self.words.start(handler.start) as u32..self.words.tokens[handler.end - 1].end;
            adopt(self.facts, symbol, body, around);
        }
    }

    /// The statements of a route file or of a group: `Route::get(..)`, `Route::prefix(..)->group(..)`.
    fn routes(&mut self, range: Range<usize>, holder: &str, controller: Option<&str>) {
        let mut at = range.start;
        while at < range.end {
            let first = self.words.at(at) == "Route"
                && self.words.at(at + 1) == ":"
                && self.words.at(at + 4) == "(";
            if !first {
                at += 1;
                continue;
            }
            let mut links = vec![Link {
                name: self.words.at(at + 3),
                open: at + 4,
            }];
            let (more, end) = self.links(self.words.behind(at + 4));
            links.extend(more);
            self.route(&links, holder, controller, at..end);
            at = end.max(at + 1);
        }
    }

    fn route(
        &mut self,
        links: &[Link<'t>],
        holder: &str,
        controller: Option<&str>,
        call: Range<usize>,
    ) {
        let of = |name: &str| {
            links
                .iter()
                .find(|link| link.name == name)
                .map(|link| self.words.arguments(link.open))
        };
        let mut guards: Vec<Named> = Vec::new();
        for link in links {
            let given = self.words.arguments(link.open);
            match link.name {
                "middleware" => guards.extend(self.guards(&given)),
                // An ability, then its model.
                "can" => guards.extend(self.guards(&given[..given.len().min(1)])),
                "withoutMiddleware" => {
                    guards.extend(self.guards(&given).into_iter().map(|mut guard| {
                        guard.path = format!("^{}", guard.path.trim_start_matches('\''));
                        guard
                    }));
                }
                _ => {}
            }
        }
        let prefix = of("prefix")
            .and_then(|given| self.text(given.first()?))
            .unwrap_or("");
        let own = of("controller").and_then(|given| self.class_of(given.first()?));
        if let Some(group) = links.iter().find(|link| link.name == "group") {
            let given = self.words.arguments(group.open);
            let Some(body) = given.last().filter(|it| self.is_code(it)).cloned() else {
                return;
            };
            let mut prefix = prefix.to_owned();
            let mut own = own;
            // `Route::group(['prefix' => 'admin', 'middleware' => 'auth'], function () {..})`
            if let [options, _] = given.as_slice() {
                for field in self.fields(options) {
                    match field.0 {
                        "prefix" => prefix = self.text(&field.1).unwrap_or("").to_owned(),
                        "middleware" => guards.extend(self.guards(std::slice::from_ref(&field.1))),
                        "controller" => own = self.class_of(&field.1),
                        _ => {}
                    }
                }
            }
            let inner = self.nameless();
            self.parts.mount(holder, &prefix, &inner);
            for guard in &guards {
                self.parts.guard_all(&inner, guard);
            }
            let controller = own.or_else(|| controller.map(str::to_owned));
            if let Some(open) = body.clone().find(|&at| self.words.at(at) == "{") {
                self.routes(
                    open + 1..self.words.behind(open),
                    &inner,
                    controller.as_deref(),
                );
            }
            return;
        }
        // The call that names the address stands anywhere in the chain.
        let Some(link) = links.iter().find(|link| {
            VERBS.contains(&link.name)
                || matches!(
                    link.name,
                    "match" | "resource" | "apiResource" | "singleton" | "view" | "livewire"
                )
        }) else {
            return;
        };
        let mut given = self.words.arguments(link.open);
        let mut verbs = vec![match link.name {
            "any" => "ANY".to_owned(),
            name => name.to_ascii_uppercase(),
        }];
        if link.name == "match" && given.len() > 2 {
            let list = given.remove(0);
            let texts = list.clone().filter_map(|at| self.text(&(at..at + 1)));
            verbs = texts.map(str::to_ascii_uppercase).collect();
        }
        let (Some(path), Some(action)) = (
            given.first().and_then(|it| self.text(it)),
            given.get(1).cloned(),
        ) else {
            return;
        };
        let path = match prefix {
            "" => path.to_owned(),
            prefix => format!(
                "{}/{}",
                prefix.trim_matches('/'),
                path.trim_start_matches('/')
            ),
        };
        let note = of("name")
            .and_then(|given| self.text(given.first()?))
            .map_or(String::new(), |name| format!("name {name}"));
        let controller = own.as_deref().or(controller);
        match link.name {
            "view" => self.operation(
                made(holder, "GET", &absolute(&path), guards, note),
                &(0..0),
                None,
                call,
            ),
            "resource" | "apiResource" | "singleton" => {
                let Some(class) = self.class_of(&action) else {
                    return;
                };
                let stated = |name: &str| -> Option<Vec<&str>> {
                    let given = of(name)?;
                    let texts = given
                        .iter()
                        .flat_map(|it| it.clone())
                        .filter_map(|at| self.text(&(at..at + 1)));
                    Some(texts.collect())
                };
                let (only, except) = (stated("only"), stated("except").unwrap_or_default());
                let api = link.name == "apiResource";
                let last = path.rsplit(['/', '.']).next().unwrap_or(&path);
                let parameter = singular(last).replace('-', "_");
                // `photos.comments` nests below a photo.
                let nested: Vec<String> = path.split('.').map(|part| part.to_owned()).collect();
                let mut base = String::new();
                for (at, part) in nested.iter().enumerate() {
                    if at > 0 {
                        base.push_str(&format!(
                            "/{{{}}}/",
                            singular(nested[at - 1].rsplit('/').next().unwrap_or(""))
                        ));
                    }
                    base.push_str(part);
                }
                let has = |name: &str| links.iter().any(|link| link.name == name);
                let single = link.name == "singleton";
                let (creates, destroys) =
                    (has("creatable"), has("creatable") || has("destroyable"));
                let shallow = has("shallow");
                let table = if single { &SINGLETON[..] } else { &RESOURCE };
                for &(method, verb, rest) in table {
                    let listed = only.as_ref().is_none_or(|only| only.contains(&method));
                    let asked = match method {
                        "create" | "store" => creates,
                        "destroy" => destroys,
                        _ => true,
                    };
                    // One member of a shallow resource needs nothing in front.
                    let one = matches!(method, "show" | "edit" | "update" | "destroy");
                    let base = if shallow && one {
                        nested[nested.len() - 1].as_str()
                    } else {
                        base.as_str()
                    };
                    if !listed
                        || single && !asked
                        || except.contains(&method)
                        || api && matches!(method, "create" | "edit")
                    {
                        continue;
                    }
                    let address =
                        format!("{base}{}", rest.replace("{}", &format!("{{{parameter}}}")));
                    let named = self.named(format!("{class}.{method}"), action.start);
                    let lines = self.words.line(call.start)..self.words.line(call.end - 1);
                    self.parts.operation(
                        self.facts,
                        Operation {
                            kind: verb,
                            path: &absolute(&address),
                            holder,
                            handler: Some(named),
                            guards: guards.clone(),
                            note: String::new(),
                            lines,
                        },
                    );
                }
            }
            _ => {
                for verb in verbs {
                    self.operation(
                        made(
                            holder,
                            &verb,
                            &absolute(&path),
                            guards.clone(),
                            note.clone(),
                        ),
                        &action,
                        controller,
                        call.clone(),
                    );
                }
            }
        }
    }

    /// `['key' => value, ..]` or `array( .. )`.
    fn fields(&self, given: &Range<usize>) -> Vec<(&'t str, Range<usize>)> {
        let open = given.start + usize::from(self.words.at(given.start) == "array");
        if !matches!(self.words.at(open), "[" | "(") {
            return Vec::new();
        }
        let list = self.words.arguments(open);
        list.into_iter()
            .filter_map(|it| {
                let key = self.text(&(it.start..it.start + 1))?;
                let arrow =
                    self.words.at(it.start + 1) == "=" && self.words.at(it.start + 2) == ">";
                arrow.then(|| (key, it.start + 3..it.end))
            })
            .collect()
    }

    /// `$app = AppFactory::create(); $app->get('/x', C::class);`
    fn slim(&mut self) {
        for at in 0..self.words.count() {
            if self.words.at(at) != "$" || !self.words.is_word(at + 1) {
                continue;
            }
            let name = self.words.at(at + 1);
            if self.words.at(at + 2) == "=" {
                let end = (at..self.words.count())
                    .find(|&at| self.words.at(at) == ";")
                    .unwrap_or(at);
                let makes = (at + 3..end).any(|at| {
                    self.words.at(at) == "AppFactory"
                        || self.words.at(at) == "App"
                            && self.words.before(at, 1) != "\\"
                            && self.words.at(at + 1) == "("
                });
                if makes {
                    self.parts.root(name);
                    let known = self.routers.iter().any(|(known, ..)| *known == name);
                    if !known {
                        let whole = 0..self.words.count();
                        self.routers.push((name, whole, name.to_owned()));
                    }
                }
            } else if self.words.at(at + 2) == "-"
                && let Some(holder) = self.router(name, at)
            {
                self.slim_calls(&holder, at + 2, at);
            }
        }
    }

    /// The router that a variable means at a token: that of the innermost group.
    fn router(&self, name: &str, at: usize) -> Option<String> {
        let mut known = self.routers.iter().rev();
        known
            .find(|(own, range, _)| *own == name && range.contains(&at))
            .map(|(.., holder)| holder.clone())
    }

    fn slim_calls(&mut self, holder: &str, behind: usize, start: usize) {
        let (links, end) = self.links(behind);
        let Some(first) = links.first() else { return };
        let given = self.words.arguments(first.open);
        let mut guards = Vec::new();
        for link in links.iter().filter(|link| link.name == "add") {
            guards.extend(self.guards(&self.words.arguments(link.open)));
        }
        match first.name {
            "add" => {
                for guard in &guards {
                    self.parts.guard_all(holder, guard);
                }
            }
            "group" => {
                let (Some(prefix), Some(body)) =
                    (given.first().and_then(|it| self.text(it)), given.get(1))
                else {
                    return;
                };
                let inner = self.nameless();
                self.parts.mount(holder, prefix, &inner);
                for guard in &guards {
                    self.parts.guard_all(&inner, guard);
                }
                let parameter = body
                    .clone()
                    .find(|&at| self.words.at(at) == "$")
                    .map(|at| self.words.at(at + 1));
                if let Some(parameter) = parameter.filter(|_| self.is_code(body)) {
                    self.routers.push((parameter, body.clone(), inner));
                }
            }
            "map" => {
                let (Some(list), Some(path), Some(action)) = (
                    given.first(),
                    given.get(1).and_then(|it| self.text(it)),
                    given.get(2),
                ) else {
                    return;
                };
                let verbs: Vec<String> = list
                    .clone()
                    .filter_map(|at| self.text(&(at..at + 1)))
                    .map(str::to_ascii_uppercase)
                    .collect();
                for verb in verbs {
                    self.operation(
                        made(holder, &verb, path, guards.clone(), String::new()),
                        action,
                        None,
                        start..end,
                    );
                }
            }
            verb if VERBS.contains(&verb) => {
                if let (Some(path), Some(action)) =
                    (given.first().and_then(|it| self.text(it)), given.get(1))
                {
                    let verb = verb.to_ascii_uppercase();
                    self.operation(
                        made(holder, &verb, path, guards, String::new()),
                        action,
                        None,
                        start..end,
                    );
                }
            }
            _ => {}
        }
    }

    /// Hooks, shortcodes and REST routes of WordPress; commands and schedules of Laravel.
    fn calls(&mut self, signatures: bool) {
        let mut rooted = false;
        let mut scheduled: Vec<&str> = Vec::new();
        for at in 0..self.words.count() {
            if signatures
                && self.words.at(at) == "signature"
                && self.words.before(at, 1) == "$"
                && self.words.at(at + 1) == "="
            {
                self.artisan(at);
            }
            // `Schedule::command(..)`, `$schedule->command(..)` with `Schedule $schedule`
            let facade = self.words.at(at) == "Schedule" && self.words.at(at + 1) == ":";
            let handed = self.words.before(at, 1) == "$"
                && self.words.at(at + 1) == "-"
                && scheduled.contains(&self.words.at(at));
            if self.words.at(at) == "Schedule" && self.words.at(at + 1) == "$" {
                scheduled.push(self.words.at(at + 2));
            }
            if (facade || handed)
                && matches!(self.words.at(at + 3), "command" | "job")
                && self.words.at(at + 4) == "("
            {
                self.schedule(at);
            }
            let plain = !matches!(
                self.words.before(at, 1),
                ">" | ":" | "function" | "$" | "\\"
            );
            if !self.words.is_word(at) || self.words.at(at + 1) != "(" || !plain {
                continue;
            }
            let given = self.words.arguments(at + 1);
            let first = given.first().and_then(|it| self.text(it));
            let call = at..self.words.behind(at + 1);
            let (kind, action) = match self.words.at(at) {
                "add_action" | "add_filter" => ("hook", given.get(1)),
                "add_shortcode" => ("shortcode", given.get(1)),
                "register_activation_hook" => ("activation", given.get(1)),
                "register_deactivation_hook" => ("deactivation", given.get(1)),
                "register_rest_route" => {
                    self.rest_route(&given, call);
                    continue;
                }
                "do_action"
                | "apply_filters"
                | "do_action_ref_array"
                | "apply_filters_ref_array" => {
                    if let Some(name) = first {
                        let scope = self.scopes.at(self.words.start(at));
                        self.parts
                            .raise(&format!("hook {name}"), scope, self.words.line(at));
                    }
                    continue;
                }
                _ => continue,
            };
            let name = if kind.ends_with("activation") {
                Some("plugin")
            } else {
                first
            };
            let (Some(name), Some(action)) = (name, action) else {
                continue;
            };
            if !rooted {
                self.parts.root("*wordpress");
                rooted = true;
            }
            self.operation(
                made("*wordpress", kind, name, Vec::new(), String::new()),
                action,
                None,
                call,
            );
        }
    }

    /// `register_rest_route( 'shop/v1', '/orders', array( 'methods' => 'GET', 'callback' => .. ) )`.
    fn rest_route(&mut self, given: &[Range<usize>], call: Range<usize>) {
        let [space, route, options, ..] = given else {
            return;
        };
        let (Some(space), Some(route)) = (self.text(space), self.text(route)) else {
            return;
        };
        // One endpoint or a list of them.
        let mut endpoints = vec![self.fields(options)];
        if endpoints[0].iter().all(|(key, _)| *key != "callback") {
            let open = options.start + usize::from(self.words.at(options.start) == "array");
            endpoints = self
                .words
                .arguments(open)
                .iter()
                .map(|it| self.fields(it))
                .collect();
        }
        self.parts.root("*rest");
        self.parts.own("*rest", "/wp-json");
        for fields in endpoints {
            let of = |name: &str| {
                fields
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.clone())
            };
            let Some(callback) = of("callback") else {
                continue;
            };
            let guard = of("permission_callback").and_then(|it| self.handler(&it, None));
            let guards: Vec<Named> = guard
                .into_iter()
                .filter(|guard| !guard.path.starts_with("__return"))
                .map(|mut guard| {
                    guard.path.push_str("()");
                    guard
                })
                .collect();
            let mut methods = Vec::new();
            for at in of("methods").unwrap_or(0..0) {
                match (self.text(&(at..at + 1)), self.words.at(at)) {
                    (Some(text), _) => methods.extend(text.split([',', '|']).map(str::trim)),
                    (None, "READABLE") => methods.push("GET"),
                    (None, "CREATABLE") => methods.push("POST"),
                    (None, "EDITABLE") => methods.extend(["POST", "PUT", "PATCH"]),
                    (None, "DELETABLE") => methods.push("DELETE"),
                    (None, "ALLMETHODS") => methods.push("ANY"),
                    _ => {}
                }
            }
            if methods.is_empty() {
                methods.push(if of("methods").is_some() {
                    "ANY"
                } else {
                    "GET"
                });
            }
            for method in methods {
                let path = format!(
                    "/{}/{}",
                    space.trim_matches('/'),
                    route.trim_start_matches('/')
                );
                self.operation(
                    made("*rest", method, &path, guards.clone(), String::new()),
                    &callback,
                    None,
                    call.clone(),
                );
            }
        }
    }

    /// `protected $signature = 'shop:cleanup {--force}';`
    fn artisan(&mut self, at: usize) {
        let name = self
            .text(&(at + 2..at + 3))
            .and_then(|text| text.split_whitespace().next());
        // A property of a command, no local of a method.
        let mut scope = self.scopes.at(self.words.start(at));
        while let Some(symbol) =
            scope.filter(|&it| !self.facts.symbols[it as usize].kind().is_type())
        {
            if self.facts.symbols[symbol as usize].kind().is_callable() {
                return;
            }
            scope = self.facts.symbols[symbol as usize].parent;
        }
        let commands = scope.is_some_and(|class| {
            let above = self.facts.symbols[class as usize]
                .signature
                .split_once("extends");
            above.is_some_and(|(_, above)| above.contains("Command"))
        });
        if let (Some(name), Some(class)) = (name.filter(|_| commands), self.own_class(at)) {
            let handler = self.named(format!("{class}.handle"), at);
            let line = self.words.line(at);
            self.parts.root("artisan");
            self.parts.own("artisan", "artisan");
            self.parts.operation(
                self.facts,
                Operation {
                    kind: "command",
                    path: name,
                    holder: "artisan",
                    handler: Some(handler),
                    guards: Vec::new(),
                    note: String::new(),
                    lines: line..line,
                },
            );
        }
    }

    /// `Schedule::command(Cleanup::class)->dailyAt('03:00')`.
    fn schedule(&mut self, at: usize) {
        let given = self.words.arguments(at + 4);
        let Some(first) = given.first() else { return };
        let class = self.class_of(first).or_else(|| {
            // `new SendReport`
            let start = first.start + 1;
            (self.words.at(first.start) == "new" && self.words.is_word(start))
                .then(|| self.class(start).0)
        });
        let command = self
            .text(first)
            .and_then(|text| text.split_whitespace().next());
        if class.is_none() && command.is_none() {
            return;
        }
        let (links, end) = self.links(self.words.behind(at + 4));
        let when: Vec<String> = links
            .iter()
            .map(|link| {
                let texts = self.words.arguments(link.open);
                let texts: Vec<&str> = texts.iter().filter_map(|it| self.text(it)).collect();
                format!("{} {}", link.name, texts.join(" "))
                    .trim_end()
                    .to_owned()
            })
            .collect();
        let handler = class.map(|class| self.named(format!("{class}.handle"), at));
        let lines = self.words.line(at)..self.words.line(end - 1);
        let line = lines.start;
        self.parts.root("schedule");
        let symbol = self.parts.operation(
            self.facts,
            Operation {
                kind: "schedule",
                path: &when.join(" "),
                holder: "schedule",
                handler,
                guards: Vec::new(),
                note: String::new(),
                lines,
            },
        );
        if let Some(command) = command {
            let name = format!("command artisan {command}");
            self.parts.raise(&name, Some(symbol), line);
        }
    }
}

/// The source with blanks for its `#` comments, which only PHP has; `#[` opens an attribute.
fn without_comments(source: &str) -> String {
    let mut made = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let comment = memchr::memchr_iter(b'#', line.as_bytes()).find(|&at| {
            let before = line[..at].trim_end();
            !line[at..].starts_with("#[")
                && (before.is_empty() || before.ends_with([';', '{', '}', ',', '(']))
        });
        match comment {
            Some(at) => {
                made.push_str(&line[..at]);
                let rest = line[at..].bytes();
                made.extend(rest.map(|byte| if byte == b'\n' { '\n' } else { ' ' }));
            }
            None => made.push_str(line),
        }
    }
    made
}

/// An operation whose handler and lines follow.
fn made<'a>(
    holder: &'a str,
    kind: &'a str,
    path: &'a str,
    guards: Vec<Named>,
    note: String,
) -> Operation<'a> {
    Operation {
        kind,
        path,
        holder,
        handler: None,
        guards,
        note,
        lines: 0..0,
    }
}

fn absolute(path: &str) -> String {
    format!("/{}", path.trim_start_matches('/'))
}

/// `order` of `orders`, `category` of `categories`.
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
