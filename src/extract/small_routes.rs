//! Addresses in languages whose web frameworks have one form of registration: cowboy, http.zig,
//! Horse, Crow, Hunchentoot, REST classes of Apex, Play (`src/extract/registrations.rs`).

use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::paired::Paired;
use super::registrations::{Named, Operation, Parts};
use super::route_reader::{RouteReader, plain};
use crate::domain::facts::Facts;
use crate::domain::filetype::FileType;

const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];

pub(super) fn add(file_type: FileType, content: &[u8], spans: &Spans, facts: &mut Facts) {
    let marks: &[&str] = match file_type {
        FileType::Erlang => &["cowboy_router"],
        FileType::Zig => &["httpz"],
        FileType::Pascal => &["THorse"],
        FileType::Cpp => &["CROW_ROUTE", "CROW_BP_ROUTE"],
        FileType::Lisp => &["define-easy-handler"],
        FileType::Apex => &["@RestResource"],
        FileType::Scala => &["routing.sird"],
        _ => return,
    };
    if !marks
        .iter()
        .any(|mark| memchr::memmem::find(content, mark.as_bytes()).is_some())
    {
        return;
    }
    let mut source = String::from_utf8_lossy(content).into_owned();
    match file_type {
        FileType::Lisp => blank(&mut source, &[("#|", "|#"), (";", "\n")], '"'),
        FileType::Pascal => blank(&mut source, &[("{", "}"), ("(*", "*)"), ("//", "\n")], '\''),
        _ => {}
    }
    let source = source.as_str();
    if file_type == FileType::Lisp {
        hunchentoot(source, spans, facts);
        return;
    }
    let bytes = source.as_bytes();
    let words = match file_type {
        #[cfg(feature = "lang-erlang")]
        FileType::Erlang => Paired::new(source, Lexer::new_erl(bytes)),
        #[cfg(feature = "lang-cpp")]
        FileType::Cpp => Paired::new(source, Lexer::new_c(bytes)),
        #[cfg(feature = "lang-csharp")]
        FileType::CSharp => Paired::new(source, Lexer::new_cs(bytes)),
        _ => Paired::new(source, Lexer::new(bytes)),
    };
    let mut reader = Reader {
        of: RouteReader::new(&words, spans, facts),
    };
    match file_type {
        FileType::Erlang => reader.cowboy(),
        FileType::Zig => reader.zig(),
        FileType::Pascal => reader.horse(),
        FileType::Cpp => reader.crow(),
        FileType::Apex => reader.apex(),
        _ => reader.sird(),
    }
    reader.of.store();
}

/// Puts blanks in place of comments; line breaks stay. `quote` encloses texts.
fn blank(source: &mut String, comments: &[(&str, &str)], quote: char) {
    let mut made = String::with_capacity(source.len());
    let mut rest = source.as_str();
    while let Some(ch) = rest.chars().next() {
        // Lisp: `"a \\" b"`, `#\\;`
        let escaped = |text: &str| quote == '"' && text.starts_with('\\');
        let end = if escaped(rest) {
            let end = rest.chars().take(2).map(char::len_utf8).sum();
            made.push_str(&rest[..end]);
            end
        } else if ch == quote {
            let mut skips = false;
            let close = rest[1..].char_indices().find(|&(at, ch)| {
                let ends = ch == quote && !skips;
                skips = !skips && escaped(&rest[1 + at..]);
                ends
            });
            let end = close.map_or(rest.len(), |(at, _)| at + 2);
            made.push_str(&rest[..end]);
            end
        } else if let Some((open, close)) = comments.iter().find(|(open, _)| rest.starts_with(open))
        {
            let inner = rest[open.len()..].find(close);
            let end = inner.map_or(rest.len(), |at| open.len() + at + close.len());
            let blanks = rest[..end].bytes();
            made.extend(blanks.map(|byte| if byte == b'\n' { '\n' } else { ' ' }));
            end
        } else {
            made.push(ch);
            ch.len_utf8()
        };
        rest = &rest[end..];
    }
    *source = made;
}

/// Whether a file is the list of addresses of a Play application.
pub(super) fn is_play(path: &str) -> bool {
    let mut parts = path.rsplit('/');
    let name = parts.next().unwrap_or("");
    parts.next() == Some("conf") && (name == "routes" || name.ends_with(".routes"))
}

/// `GET /orders/:id controllers.OrderController.show(id: Long)`, `-> /v1/posts posts.PostRouter`.
pub(super) fn play(source: &str, facts: &mut Facts) {
    let mut parts = Parts::default();
    parts.root("routes");
    for (line, text) in (1_u32..).zip(source.lines()) {
        let mut words = text.split_whitespace();
        let (Some(verb), Some(path), Some(target)) = (words.next(), words.next(), words.next())
        else {
            continue;
        };
        if verb == "->" {
            let named = Named {
                path: target.to_owned(),
                scope: None,
                line,
            };
            parts.mount_named("routes", path, &named);
            continue;
        }
        if !VERBS.iter().any(|known| verb.eq_ignore_ascii_case(known)) || !path.starts_with('/') {
            continue;
        }
        let handler = target
            .split('(')
            .next()
            .unwrap_or(target)
            .trim_start_matches('@');
        let made = Operation {
            handler: Some(Named {
                path: handler.to_owned(),
                scope: None,
                line,
            }),
            lines: line..line,
            ..plain("routes", verb, path)
        };
        parts.member(facts, made);
    }
    parts.store(facts);
}

/// `(define-easy-handler (show-order :uri "/orders") (id) (load-order id))`.
fn hunchentoot(source: &str, spans: &Spans, facts: &mut Facts) {
    let words = Paired::new(source, Lexer::new(b""));
    let mut reader = RouteReader::new(&words, spans, facts);
    reader.parts.root("easy");
    let mut from = 0;
    while let Some(found) = source[from..].find("define-easy-handler") {
        let start = from + found;
        from = start + "define-easy-handler".len();
        let head = &source[from..];
        let Some(close) = head.find(')') else {
            continue;
        };
        let Some((_, uri)) = head[..close].split_once(":uri") else {
            continue;
        };
        let Some(path) = uri
            .trim_start()
            .strip_prefix('"')
            .and_then(|uri| uri.split('"').next())
        else {
            continue;
        };
        let open = source[..start].rfind('(').unwrap_or(start);

        let end = form_end(source, open);
        let line =
            |at: usize| 1 + memchr::memchr_iter(b'\n', &source.as_bytes()[..at]).count() as u32;
        let made = Operation {
            lines: line(open)..line(end),
            ..plain("easy", "ANY", path)
        };
        reader.register_bytes(made, from + close..end, open);
    }
    reader.store();
}

/// The end of the form that opens at `open`.
fn form_end(source: &str, open: usize) -> usize {
    let (mut depth, mut text, mut skip) = (0_usize, false, false);
    for (at, byte) in source.bytes().enumerate().skip(open) {
        if skip {
            skip = false;
            continue;
        }
        match byte {
            b'\\' => skip = true,
            b'"' => text = !text,
            b'(' if !text => depth += 1,
            b')' if !text => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    source.len().saturating_sub(1)
}

struct Reader<'t, 'f> {
    of: RouteReader<'t, 'f>,
}

impl Reader<'_, '_> {
    /// `{"/orders/:id", order_h, []}` inside of `cowboy_router:compile([..])`.
    fn cowboy(&mut self) {
        let words = self.of.words;
        for at in 0..words.count() {
            if words.at(at) != "cowboy_router" || words.at(at + 1) != ":" || words.at(at + 3) != "("
            {
                continue;
            }
            // The table may stand in a variable of the function.
            let given = words.arguments(at + 3);
            let mut range = at..words.behind(at + 3);
            if let [table] = given.as_slice()
                && table.len() == 1
            {
                let name = words.at(table.start);
                let bound = (0..at)
                    .rev()
                    .find(|&at| words.at(at) == name && words.at(at + 1) == "=");
                let Some(bound) = bound.filter(|&it| self.of.function(it) == self.of.function(at))
                else {
                    continue;
                };
                range = bound + 2..words.behind(bound + 2);
            }
            self.of.parts.root("cowboy");
            for open in range.filter(|&at| words.at(at) == "{") {
                let given = words.arguments(open);
                let [path, .., module, _] = given.as_slice() else {
                    continue;
                };
                let Some(path) = self
                    .of
                    .text(path.start)
                    .filter(|text| text.starts_with('/'))
                else {
                    continue;
                };
                if words.is_word(module.start) && module.len() == 1 {
                    let mut handler = self.of.named(module.start);
                    handler.path = format!("{}.init", words.at(module.start));
                    let made = Operation {
                        handler: Some(handler),
                        ..plain("cowboy", "ANY", path)
                    };
                    self.of.register(made, None, open..words.behind(open));
                }
            }
        }
    }

    /// `var api = router.group("/api", .{}); api.get("/orders/:id", show, .{})`.
    fn zig(&mut self) {
        let words = self.of.words;
        for at in 0..words.count() {
            if words.at(at) != "." || words.at(at + 2) != "(" {
                continue;
            }
            let given = words.arguments(at + 2);
            let holder = self.of.router(at.saturating_sub(1));
            // `var router = try server.router(.{})`
            let start = (at.saturating_sub(12)..at)
                .rev()
                .find(|&at| words.at(at) == "=" || words.at(at) == ";");
            let name = start
                .filter(|&at| words.at(at) == "=" && at > 0)
                .map(|at| at - 1);
            match (words.at(at + 1), holder) {
                ("router", None) => {
                    if let Some(name) = name {
                        let holder = self.of.nameless();
                        self.of.parts.root(&holder);
                        self.of.declare(name, &holder);
                    }
                }
                ("group", Some(holder)) => {
                    let path = given.first().and_then(|it| self.of.text(it.start));
                    if let (Some(name), Some(path)) = (name, path) {
                        let inner = self.of.nameless();
                        self.of.parts.mount(&holder, path, &inner);
                        self.of.declare(name, &inner);
                    }
                }
                (method, Some(holder)) => {
                    let verb = method.trim_start_matches("try");
                    let kind = match verb.to_ascii_lowercase() {
                        verb if VERBS.contains(&verb.as_str()) => verb.to_ascii_uppercase(),
                        verb if verb == "all" => "ANY".to_owned(),
                        _ => continue,
                    };
                    let [path, handler, ..] = given.as_slice() else {
                        continue;
                    };
                    if let Some(path) = self.of.text(path.start) {
                        self.direct(
                            &holder,
                            &kind,
                            path,
                            handler.start,
                            at..words.behind(at + 2),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// An operation whose handler a name states.
    fn direct(
        &mut self,
        holder: &str,
        kind: &str,
        path: &str,
        handler: usize,
        call: std::ops::Range<usize>,
    ) {
        let named = self
            .of
            .words
            .is_word(handler)
            .then(|| self.of.named(handler));
        let made = Operation {
            handler: named,
            ..plain(holder, kind, path)
        };
        self.of.register(made, None, call);
    }

    /// `THorse.Group.Prefix('/api').Get('/orders/:id', ShowOrder)`.
    fn horse(&mut self) {
        let words = self.of.words;
        self.of.parts.root("horse");
        for at in 0..words.count() {
            if words.at(at) != "THorse" {
                continue;
            }
            let mut holder = "horse".to_owned();
            let mut next = at + 1;
            while words.at(next) == "." && words.is_word(next + 1) {
                let open = next + 2;
                if words.at(open) != "(" {
                    next += 2;
                    continue;
                }
                let given = words.arguments(open);
                let end = words.behind(open);
                let path = given.first().and_then(|it| self.of.text(it.start));
                let method = words.at(next + 1).to_ascii_lowercase();
                match (method.as_str(), path, given.as_slice()) {
                    ("prefix" | "route", Some(path), [_]) => {
                        let inner = self.of.nameless();
                        self.of.parts.mount(&holder, path, &inner);
                        holder = inner;
                    }
                    ("use", None, [guard]) if words.is_word(guard.start) => {
                        let guard = self.of.named(guard.start);
                        self.of.parts.guard(&holder, &guard, "");
                    }
                    (verb, Some(path), [_, .., handler])
                        if VERBS.contains(&verb) || verb == "all" =>
                    {
                        let kind = if verb == "all" {
                            "ANY".to_owned()
                        } else {
                            verb.to_ascii_uppercase()
                        };
                        if words.at(handler.start).eq_ignore_ascii_case("procedure") {
                            let made = plain(&holder, &kind, path);
                            self.of.register(made, Some(handler.clone()), next + 1..end);
                        } else {
                            self.direct(&holder, &kind, path, handler.start, next + 1..end);
                        }
                    }
                    _ => {}
                }
                next = end;
            }
        }
    }

    /// `CROW_ROUTE(app, "/orders/<int>").methods("GET"_method)([](int id) { .. })`.
    fn crow(&mut self) {
        let words = self.of.words;
        for at in 0..words.count() {
            if !matches!(words.at(at), "CROW_ROUTE" | "CROW_BP_ROUTE")
                || words.at(at + 1) != "("
                || words.before(at, 1) == "define"
            {
                continue;
            }
            let given = words.arguments(at + 1);
            let Some(path) = given.get(1).and_then(|it| self.of.text(it.start)) else {
                continue;
            };
            let mut next = words.behind(at + 1);
            let mut verbs: Vec<String> = Vec::new();
            while words.at(next) == "." && words.at(next + 2) == "(" {
                if words.at(next + 1) == "methods" {
                    // `"GET"_method`, `crow::HTTPMethod::POST`
                    for at in next + 3..words.behind(next + 2) {
                        let word = words.at(at).trim_end_matches("_method").trim_matches('"');
                        if VERBS.iter().any(|verb| word.eq_ignore_ascii_case(verb)) {
                            verbs.push(word.to_ascii_uppercase());
                        }
                    }
                }
                next = words.behind(next + 2);
            }
            if verbs.is_empty() {
                verbs.push("GET".to_owned());
            }
            if words.at(next) != "(" {
                continue;
            }
            // A blueprint answers below its own prefix, which is not followed.
            if words.at(at) == "CROW_ROUTE" {
                self.of.parts.root("crow");
            }
            let holder = if words.at(at) == "CROW_ROUTE" {
                "crow"
            } else {
                "blueprint"
            };
            let end = words.behind(next);
            for verb in verbs {
                if words.at(next + 1) == "[" {
                    self.of
                        .register(plain(holder, &verb, path), Some(next + 1..end - 1), at..end);
                } else {
                    let handler = next + 1 + usize::from(words.at(next + 1) == "&");
                    self.direct(holder, &verb, path, handler, at..end);
                }
            }
        }
    }

    /// `@RestResource(urlMapping='/orders/*') global class OrderApi { @HttpGet .. }`.
    fn apex(&mut self) {
        let words = self.of.words;
        let mut base = None;
        for at in 0..words.count() {
            if words.at(at) != "@" {
                continue;
            }
            let name = words.at(at + 1).to_ascii_lowercase();
            if name == "restresource" && words.at(at + 2) == "(" {
                let text = (at + 3..words.behind(at + 2)).find_map(|at| self.of.text(at));
                base =
                    text.map(|text| format!("/services/apexrest/{}", text.trim_start_matches('/')));
                continue;
            }
            let (Some(verb), Some(base)) = (name.strip_prefix("http"), &base) else {
                continue;
            };
            if !VERBS.contains(&verb) {
                continue;
            }
            let method = (at + 2..(at + 30).min(words.count()))
                .find(|&at| words.is_word(at) && words.at(at + 1) == "(");
            if let Some(method) = method {
                self.of.parts.root("rest");
                let (kind, path) = (verb.to_ascii_uppercase(), base.clone());
                self.direct("rest", &kind, &path, method, at..method + 1);
            }
        }
    }

    /// `case GET(p"/$id") => controller.show(id)` of a router that `conf/routes` mounts.
    fn sird(&mut self) {
        let words = self.of.words;
        for at in 0..words.count() {
            let verb = words.at(at + 1);
            if words.at(at) != "case"
                || words.at(at + 2) != "("
                || !VERBS
                    .iter()
                    .any(|known| *known == verb.to_ascii_lowercase())
            {
                continue;
            }
            let path = (words.at(at + 3) == "p")
                .then(|| words.quoted(at + 4))
                .flatten();
            let (Some((_, path)), Some(class)) = (path, self.of.class(at)) else {
                continue;
            };
            let from = words.behind(at + 2);
            let mut end = from;
            while end < words.count() && !matches!(words.at(end), "case" | "}") {
                end = if words.opens(end) {
                    words.behind(end)
                } else {
                    end + 1
                };
            }
            let holder = format!("type:{class}");
            self.of.parts.names(&holder, class);
            self.of
                .register(plain(&holder, verb, path), Some(from..end), at..end);
        }
    }
}
