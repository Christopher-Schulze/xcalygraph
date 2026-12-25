//! Uses of file-based routes by path (`super::routes`): `fetch("/api/posts", { method: "POST" })`,
//! `<Link href="/login">`, `` router.push(`/editor/${id}`) ``. The literal and what it is used for
//! are facts of the file; the resolver decides which route of the same application answers.

use super::fast::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{Facts, NO_ARITY, ROUTE_USE, Ref, RefKind, SymKind};

/// Calls that send a request to a path, `GET` unless the options name a method.
const REQUESTS: [&str; 4] = ["fetch", "$fetch", "useFetch", "ofetch"];
/// Hooks and helpers that hand the path to a fetcher.
const FETCHERS: [&str; 4] = ["useSWR", "useSWRImmutable", "useSWRInfinite", "preload"];
/// Calls that lead to a page.
const NAVIGATIONS: [&str; 10] = [
    "push",
    "replace",
    "prefetch",
    "redirect",
    "permanentRedirect",
    "navigate",
    "goto",
    "revalidatePath",
    "rewrite",
    "URL",
];
/// Attributes that hold a link.
const LINKS: [&str; 2] = ["href", "to"];
/// Receivers whose `get("/path", handler)` declares a route instead of asking for one.
const SERVERS: [&str; 7] = [
    "app", "router", "route", "server", "fastify", "http", "rest",
];

/// The uses in a component file, whose markup is no script. Its script blocks were read before.
pub fn add(source: &str, component: u32, facts: &mut Facts) {
    facts.refs.retain(|reference| {
        reference
            .qualifier
            .as_deref()
            .is_none_or(|qualifier| !qualifier.starts_with(ROUTE_USE))
    });
    if names_path(source) {
        let tokens: Vec<Token> = Lexer::new_ts(source.as_bytes()).collect();
        let holders = &facts.symbols;
        let scope_of = |line: u32| {
            let around = (0_u32..).zip(holders).filter(|(_, symbol)| {
                symbol.kind() != SymKind::Op && symbol.line <= line && line <= symbol.end_line
            });
            around
                .min_by_key(|(_, symbol)| symbol.end_line - symbol.line)
                .map_or(component, |(at, _)| at)
        };
        let found = find(source, &tokens, &|token| Some(scope_of(token.line)));
        facts.refs.extend(found);
    }
}

/// Whether the source writes a path at all.
pub(super) fn names_path(source: &str) -> bool {
    ["\"/", "'/", "`/", "}/"]
        .iter()
        .any(|start| memchr::memmem::find(source.as_bytes(), start.as_bytes()).is_some())
}

/// The paths among the tokens with what they are used for.
pub(super) fn find(
    source: &str,
    tokens: &[Token],
    scope_of: &dyn Fn(&Token) -> Option<u32>,
) -> Vec<Ref> {
    let reader = Reader { source, tokens };
    let mut found = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let token = tokens[at];
        let start = token.start as usize;
        let (path, end) = match (token.kind, source.as_bytes().get(start + 1)) {
            (Tok::Str | Tok::Rune, Some(b'/')) => (
                literal(reader.text(at).trim_matches(['"', '\''])),
                token.end as usize,
            ),
            (Tok::RawStr, Some(b'/' | b'$')) if reader.text(at).starts_with('`') => {
                template(source, start)
            }
            _ => {
                at += 1;
                continue;
            }
        };
        // `"/users/" + id` has one more part.
        let path = path.map(|path| {
            let more = path.len() > 1 && path.ends_with('/') && reader.follows(end, "+");
            if more { path + "*" } else { path }
        });
        if let Some(path) = path
            && let Some(purpose) = reader.purpose(at)
            // `/` alone is a separator more often than a path.
            && (path != "/" || purpose == "page")
        {
            let requests = !matches!(purpose.trim_end_matches('?'), "page" | "");
            found.push(Ref {
                kind: if requests {
                    RefKind::Call
                } else {
                    RefKind::Value
                },
                name: path.into(),
                qualifier: Some(format!("{ROUTE_USE}{purpose}").into()),
                scope: scope_of(&token),
                line: token.line,
                arity: NO_ARITY,
                byte: token.start,
            });
        }
        at += 1;
        while tokens
            .get(at)
            .is_some_and(|token| (token.start as usize) < end)
        {
            at += 1;
        }
    }
    found
}

struct Reader<'a> {
    source: &'a str,
    tokens: &'a [Token],
}

impl<'a> Reader<'a> {
    fn text(&self, at: usize) -> &'a str {
        self.tokens.get(at).map_or("", |token| {
            &self.source[token.start as usize..token.end as usize]
        })
    }

    /// Whether `sign` is the next text behind a byte.
    fn follows(&self, end: usize, sign: &str) -> bool {
        let rest = self.source.get(end..).unwrap_or_default();
        rest.trim_start().starts_with(sign)
    }

    fn is_comment(&self, at: usize) -> bool {
        matches!(self.tokens[at].kind, Tok::LineComment | Tok::BlockComment)
    }

    /// The code token some steps in front of `at`.
    fn back(&self, at: usize, steps: usize) -> Option<usize> {
        (0..at)
            .rev()
            .filter(|&at| !self.is_comment(at))
            .nth(steps - 1)
    }

    fn before(&self, at: usize, steps: usize) -> &'a str {
        self.back(at, steps).map_or("", |at| self.text(at))
    }

    /// The method that a request uses, `page` for a link, nothing for a path whose use is
    /// unknown; a trailing `?` marks a convention. `None`: no path of a route.
    fn purpose(&self, at: usize) -> Option<String> {
        match self.before(at, 1) {
            "from" | "import" | "require" => return None,
            "=" => {
                return match self.before(at, 2) {
                    name if LINKS.contains(&name) => Some("page".to_owned()),
                    "src" | "className" | "class" | "d" => None,
                    _ => Some("?".to_owned()),
                };
            }
            // `href={"/login"}`
            "{" if self.before(at, 2) == "=" => {
                let link = LINKS.contains(&self.before(at, 3));
                return Some(if link { "page" } else { "?" }.to_owned());
            }
            "(" => {}
            _ => return Some("?".to_owned()),
        }
        let mut callee = self.back(at, 2)?;
        // `fetch<Post[]>("/api/posts")`
        if self.text(callee) == ">" {
            let mut depth = 0_usize;
            loop {
                match self.text(callee) {
                    ">" => depth += 1,
                    "<" => depth -= 1,
                    ";" | "{" | "}" => return Some("?".to_owned()),
                    _ => {}
                }
                callee = self.back(callee, 1)?;
                if depth == 0 {
                    break;
                }
            }
        }
        let name = self.text(callee);
        if matches!(name, "import" | "require") {
            return None;
        }
        let member = self.before(callee, 1) == ".";
        if REQUESTS.contains(&name) {
            return Some(self.method(at));
        }
        if FETCHERS.contains(&name) {
            return Some("GET?".to_owned());
        }
        if NAVIGATIONS.contains(&name) {
            return Some("page".to_owned());
        }
        let method = matches!(
            name,
            "get" | "post" | "put" | "patch" | "delete" | "head" | "options"
        );
        if member && method {
            let receiver = self.before(callee, 2);
            return (!SERVERS.contains(&receiver))
                .then(|| format!("{}?", name.to_ascii_uppercase()));
        }
        Some("?".to_owned())
    }

    /// `method: "POST"` in the options of the call whose first argument is at `at`.
    fn method(&self, at: usize) -> String {
        let mut depth = 0_usize;
        for next in at + 1..self.tokens.len() {
            match self.text(next) {
                "(" | "[" | "{" => depth += 1,
                ")" if depth == 0 => break,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                "method" if depth == 1 => {
                    let value = self.text(next + 2);
                    let written = self.text(next + 1) == ":"
                        && self
                            .tokens
                            .get(next + 2)
                            .is_some_and(|token| matches!(token.kind, Tok::Str | Tok::Rune));
                    return if written {
                        value.trim_matches(['"', '\'']).to_ascii_uppercase()
                    } else {
                        "?".to_owned()
                    };
                }
                _ => {}
            }
        }
        "GET".to_owned()
    }
}

/// The path of a string: `/login?from=x` without its query.
fn literal(text: &str) -> Option<String> {
    let path = text.split(['?', '#']).next().unwrap_or_default();
    is_path(path).then(|| path.to_owned())
}

/// The path of a template string and the byte behind it; `*` stands for a part with a
/// substitution, a substitution in front is the address of the server.
fn template(source: &str, start: usize) -> (Option<String>, usize) {
    let bytes = source.as_bytes();
    let mut path = String::new();
    let mut at = start + 1;
    let mut copied = at;
    while at < bytes.len() && bytes[at] != b'`' {
        if bytes[at] == b'\\' {
            at += 2;
            continue;
        }
        if bytes[at] != b'$' || bytes.get(at + 1) != Some(&b'{') {
            at += 1;
            continue;
        }
        path.push_str(&source[copied..at]);
        let mut depth = 0_usize;
        while at < bytes.len() {
            match bytes[at] {
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            at += 1;
        }
        at = (at + 1).min(bytes.len());
        copied = at;
        if !path.is_empty() || bytes.get(at) != Some(&b'/') {
            path.push('*');
        }
    }
    let end = at.min(bytes.len());
    if copied < end {
        path.push_str(source.get(copied..end).unwrap_or_default());
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path
        .split('/')
        .map(|part| if part.contains('*') { "*" } else { part })
        .collect();
    let path = parts.join("/");
    (is_path(&path).then_some(path), end + 1)
}

/// `/api/posts`, no file (`/logo.png`), host (`//cdn`) or pattern.
fn is_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    path.len() <= 200
        && !rest.starts_with('/')
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/-_~%@:*".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uses(source: &str) -> Vec<String> {
        let mut facts = Facts::default();
        add(source, 0, &mut facts);
        facts
            .refs
            .iter()
            .map(|it| {
                let purpose = it.qualifier.as_deref().unwrap_or_default();
                format!("{} {}", &purpose[ROUTE_USE.len()..], it.name)
            })
            .collect()
    }

    #[test]
    fn paths_carry_what_they_are_used_for() {
        for (source, expected) in [
            ("fetch('/api/posts')", "GET /api/posts"),
            (
                "await fetch(`/api/posts/${post.id}?a=1`, { headers: { method: 'x' }, method: 'DELETE' })",
                "DELETE /api/posts/*",
            ),
            ("fetch<Post[]>(\"/api/posts\", { method })", "? /api/posts"),
            ("fetch(`${process.env.URL}/api/og`)", "GET /api/og"),
            ("useSWR('/api/user', fetcher)", "GET? /api/user"),
            ("axios.post('/api/posts', body)", "POST? /api/posts"),
            ("<Link href=\"/login?next=1\">", "page /login"),
            ("<a href={`/editor/x-${id}`}>", "page /editor/*"),
            ("router.push(\"/\")", "page /"),
            ("const items = [{ title: 'A', url: '/docs' }]", "? /docs"),
        ] {
            assert_eq!(uses(source), [expected], "{source}");
        }
        for source in [
            "import x from '/src/main'",
            "// fetch('/api/posts')",
            "app.get('/posts', list)",
            "<img src=\"/logo\" />",
            "const icon = '/logo.png'",
            "const host = '//cdn/x'",
            "const pattern = '/(a|b)'",
        ] {
            assert_eq!(uses(source), Vec::<String>::new(), "{source}");
        }
        // Cut off anywhere, the reader still ends.
        let source = "fetch<A<B>>(`/a/${b(`/c/${d}`)}/e`, { method: 'PUT' }); x = { href: '/f' }";
        for end in 0..source.len() {
            uses(&source[..end]);
        }
    }
}
