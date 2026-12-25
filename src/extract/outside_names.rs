//! Strings that name something outside of their file: the address of a request
//! (`client.get("/users/1")`, `http.NewRequest("POST", srv.URL+"/users", body)`) and the key of a
//! configuration file (`@Value("${server.port}")`, `data["server"]["port"]`). The resolver keeps
//! those that a route or a configuration file of the tree really declares.

use super::constant_reads::Scopes;
use super::engine::Spans;
use crate::domain::facts::{
    CONFIG_READ, Facts, NAMED_QUERY, NO_ARITY, PROCEDURE, ROUTE_USE, Ref, RefKind, SymKind,
};
use crate::domain::filetype::FileType;

const METHODS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];
/// Calls around an address that only build its text.
const BUILDERS: [&str; 12] = [
    "Sprintf", "format", "url", "urljoin", "join", "create", "from", "Uri", "URI", "URL", "parse",
    "of",
];
/// Calls that give an address to a handler: `router.add("GET", "/users", list)`.
const REGISTERING: [&str; 11] = [
    "add",
    "route",
    "handle",
    "handlefunc",
    "map",
    "on",
    "register",
    "match",
    "any",
    "methods",
    "add_route",
];
/// Calls whose text names a module or a file.
const LOADING: [&str; 6] = [
    "require",
    "import",
    "include",
    "source",
    "use",
    "import_module",
];
const LONGEST: usize = 200;

/// Adds the addresses and keys that a source names.
pub(super) fn add(
    file_type: FileType,
    generated: bool,
    text: &str,
    spans: &Spans,
    facts: &mut Facts,
) {
    let mut found: Vec<Ref> = Vec::new();
    let mut push = |name: String, qualifier: String, kind: RefKind, byte: usize| {
        found.push(Ref {
            kind,
            name: name.as_str().into(),
            qualifier: Some(qualifier.as_str().into()),
            scope: None,
            line: 0,
            arity: NO_ARITY,
            byte: byte as u32,
        });
    };
    // Scripts have a reader of their own for addresses (`super::route_uses`).
    let script = matches!(
        file_type,
        FileType::JavaScript | FileType::TypeScript | FileType::Vue | FileType::Svelte
    );
    // Generated code says which remote procedure and which query it stands for.
    procedures(text, &mut push);
    queries(text, &mut push);
    if !script && !generated {
        requests(file_type, text, &mut push);
    }
    if !generated {
        keys(text, &mut push);
    }
    if found.is_empty() {
        return;
    }
    let scopes = Scopes::new(spans);
    found.sort_by_key(|it| it.byte);
    let registered: Vec<u32> = facts
        .symbols
        .iter()
        .filter(|symbol| symbol.kind() == SymKind::Op)
        .map(|symbol| symbol.line)
        .collect();
    let mut line = 1_u32;
    let mut counted = 0_usize;
    for mut reference in found {
        let byte = reference.byte as usize;
        line += memchr::memchr_iter(b'\n', &text.as_bytes()[counted..byte]).count() as u32;
        counted = byte;
        reference.line = line;
        reference.scope = scopes.at(byte);
        // `router.get("/users", list)` declares the route.
        let declares = reference.kind == RefKind::Call && registered.contains(&line);
        if !declares && !commented(text, byte) {
            facts.refs.push(reference);
        }
    }
}

/// Whether the line up to `at` starts as a comment.
fn commented(text: &str, at: usize) -> bool {
    let start = memchr::memrchr(b'\n', &text.as_bytes()[..at]).map_or(0, |it| it + 1);
    let line = text[start..at].trim_start();
    ["//", "#", "*", "/*", "--"]
        .iter()
        .any(|sign| line.starts_with(sign) && !line.starts_with("#["))
}

/// `"/shop.CartService/AddItem"`: the path of a procedure of gRPC.
fn procedures(text: &str, push: &mut impl FnMut(String, String, RefKind, usize)) {
    let bytes = text.as_bytes();
    for at in memchr::memchr_iter(b'/', bytes) {
        let quote = at.checked_sub(1).and_then(|before| bytes.get(before));
        let Some(&quote @ (b'"' | b'\'')) = quote else {
            continue;
        };
        let length = memchr::memchr(quote, &bytes[at..bytes.len().min(at + LONGEST)]);
        let Some(path) = length.and_then(|length| text.get(at + 1..at + length)) else {
            continue;
        };
        let Some((service, method)) = path.split_once('/') else {
            continue;
        };
        let word = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|it| it.is_ascii_alphanumeric() || it == b'_')
        };
        let declared = service
            .rsplit_once('.')
            .is_some_and(|(_, name)| name.starts_with(|first: char| first.is_ascii_uppercase()));
        if declared && word(method) && service.split('.').all(word) {
            push(
                path.to_owned(),
                format!("{ROUTE_USE}{PROCEDURE}"),
                RefKind::Value,
                at - 1,
            );
        }
    }
}

/// `-- name: GetBook :one` in the text of a query that a generator copied from a `.sql` file.
fn queries(text: &str, push: &mut impl FnMut(String, String, RefKind, usize)) {
    for at in memchr::memmem::find_iter(text.as_bytes(), QUERY_NAME.as_bytes()) {
        let sign = text[..at].trim_end();
        let sign = ["--", "/*", "#"].iter().find(|it| sign.ends_with(**it));
        let start = sign.and_then(|sign| text[..at].rfind(sign));
        if let Some(name) = start.and_then(|start| query_name(&text[start..])) {
            push(
                name.to_owned(),
                format!("{ROUTE_USE}{NAMED_QUERY}"),
                RefKind::Value,
                at,
            );
        }
    }
}

const QUERY_NAME: &str = "name: ";

/// The name in a comment `-- name: GetBook :one` or `/* name: GetBook :one */`.
pub(super) fn query_name(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let comment = ["--", "/*", "#"]
        .iter()
        .find_map(|sign| line.strip_prefix(sign))?;
    let rest = comment.trim_start().strip_prefix(QUERY_NAME)?;
    let (name, rest) = rest.split_once(' ')?;
    let plain = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    (plain && !name.is_empty() && rest.starts_with(':')).then_some(name)
}

fn requests(
    file_type: FileType,
    text: &str,
    push: &mut impl FnMut(String, String, RefKind, usize),
) {
    let bytes = text.as_bytes();
    for at in memchr::memchr_iter(b'/', bytes) {
        let Some(&before) = at.checked_sub(1).and_then(|before| bytes.get(before)) else {
            continue;
        };
        let start = match before {
            b'"' | b'\'' => at - 1,
            // `"{BASE}/users"`: a substitution in front is the address of the server.
            b'}' => match substituted(bytes, at - 1) {
                Some(start) => start,
                None => continue,
            },
            _ => continue,
        };
        if bytes[start] == b'\'' && !single_quotes(file_type) {
            continue;
        }
        let Some((path, end)) = address(bytes, at, bytes[start]) else {
            continue;
        };
        let Some(path) = continued(text, path, end) else {
            continue;
        };
        if let Some(method) = method_of(file_type, text, start) {
            let qualifier = format!("{ROUTE_USE}{}?", method.to_ascii_uppercase());
            push(path, qualifier, RefKind::Call, start);
        }
    }
}

fn single_quotes(file_type: FileType) -> bool {
    matches!(
        file_type,
        FileType::Python
            | FileType::Ruby
            | FileType::Php
            | FileType::Groovy
            | FileType::Dart
            | FileType::Lua
            | FileType::Bash
    )
}

/// The quote in front of a substitution that ends at `close` and opens a string.
fn substituted(bytes: &[u8], close: usize) -> Option<usize> {
    let floor = close.saturating_sub(LONGEST);
    let mut depth = 0_usize;
    for at in (floor..=close).rev() {
        match bytes[at] {
            b'}' => depth += 1,
            b'{' => {
                depth -= 1;
                if depth == 0 {
                    let sign = at.checked_sub(1).map(|at| bytes[at]);
                    let quote = match sign {
                        Some(b'$' | b'#') => at.checked_sub(2)?,
                        _ => at.checked_sub(1)?,
                    };
                    return matches!(bytes[quote], b'"' | b'\'').then_some(quote);
                }
            }
            b'\n' => return None,
            _ => {}
        }
    }
    None
}

/// The address that starts at `at` up to the closing quote, `*` for every substitution, and the
/// byte behind the quote.
fn address(bytes: &[u8], at: usize, quote: u8) -> Option<(String, usize)> {
    let mut path = String::new();
    let mut next = at;
    let mut query = false;
    loop {
        let byte = *bytes.get(next)?;
        if next - at > LONGEST || byte == b'\n' || byte == b'\\' {
            return None;
        }
        if byte == quote {
            break;
        }
        let ahead = bytes.get(next + 1).copied().unwrap_or(0);
        let mut part = None;
        match byte {
            b'?' | b'#' if ahead != b'{' => query = true,
            b'{' => part = Some(group(bytes, next)?),
            b'$' | b'#' if ahead == b'{' => part = Some(group(bytes, next + 1)?),
            b'$' | b':' if ahead.is_ascii_alphabetic() => {
                let word = bytes[next + 1..].iter();
                let word = word.take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_');
                part = Some(next + 1 + word.count());
            }
            b'%' if ahead.is_ascii_alphabetic() => part = Some(next + 2),
            _ => {}
        }
        if let Some(end) = part {
            if !query {
                path.push('*');
            }
            next = end;
            continue;
        }
        if !query {
            let allowed = byte.is_ascii_alphanumeric() || b"/-_~%@.".contains(&byte);
            if !allowed {
                return None;
            }
            path.push(char::from(byte));
        }
        next += 1;
    }
    // `/` alone is a separator more often than an address, `//` starts a host.
    let named = path.bytes().any(|byte| byte.is_ascii_alphanumeric());
    (named && !path.starts_with("//")).then_some((path, next + 1))
}

/// The byte behind the bracket that closes the one at `open`.
fn group(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (at, &byte) in bytes.iter().enumerate().skip(open).take(LONGEST) {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            b'\n' => return None,
            _ => {}
        }
    }
    None
}

/// `"/users/" + id` has one more part; a part with a substitution is `*`.
fn continued(text: &str, mut path: String, end: usize) -> Option<String> {
    let rest = text[end..].trim_start_matches([' ', '\t']);
    let joined = rest.starts_with('+') || rest.starts_with(". ") || rest.starts_with(".$");
    if joined && path.ends_with('/') {
        path.push('*');
    }
    let parts: Vec<&str> = path
        .split('/')
        .map(|part| if part.contains('*') { "*" } else { part })
        .collect();
    let path = parts.join("/");
    // `/img/logo.png` is a file.
    let last = path.rsplit('/').next().unwrap_or("");
    (!last.contains('.')).then_some(path)
}

/// The method of the call that gets the string at `start`.
fn method_of(file_type: FileType, text: &str, start: usize) -> Option<&'static str> {
    let bytes = text.as_bytes();
    let mut at = start;
    // `f"..."`, `$"..."`, `&"..."`
    while at > 0 && matches!(bytes[at - 1], b'f' | b'r' | b'$' | b'@' | b'&') {
        at -= 1;
    }
    for _ in 0..4 {
        let mut front = text[..at].trim_end();
        // `srv.URL + "/users"`
        if let Some(left) = front.strip_suffix('+').or_else(|| front.strip_suffix(" .")) {
            let left = left.trim_end();
            front = left
                .trim_end_matches(|ch: char| ch.is_alphanumeric() || "_.()[]$:>-".contains(ch))
                .trim_end();
            // The brackets of the operand can include the one of the call.
            if !front.ends_with(['(', ',']) {
                let operand = &left[front.len()..];
                let open = operand.find('(')?;
                front = &left[..front.len() + open + 1];
            }
        }
        if let Some(call) = front.strip_suffix('(') {
            let name = last_word(call);
            // `@Route.get("/users")`
            let owner =
                call.trim_end_matches(|ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '.'));
            if owner.ends_with('@') && call[owner.len()..].contains('.') {
                return None;
            }
            if let Some(method) = verb(name) {
                return Some(method);
            }
            if matches!(name, "uri" | "path" | "url") && call.ends_with(&format!(".{name}")) {
                return method_before(call);
            }
            if !BUILDERS.contains(&name.trim_end_matches('!')) {
                return None;
            }
            at = call.len() - name.len();
            // `fmt.Sprintf`, `new Uri`
            let around = text[..at].trim_end_matches(|ch: char| {
                ch.is_alphanumeric() || matches!(ch, '_' | '.' | ':' | '&')
            });
            at = around
                .trim_end()
                .strip_suffix("new")
                .unwrap_or(around)
                .len();
            continue;
        }
        if let Some(list) = front.strip_suffix(',') {
            let open = unclosed(list)?;
            let argument = list[open + 1..].rsplit(',').next().unwrap_or("");
            let name = last_word(&list[..open]).to_ascii_lowercase();
            if REGISTERING.contains(&name.as_str()) {
                return None;
            }
            return stated(argument).or_else(|| verb(last_word(&list[..open])));
        }
        // `get "/users"`
        if file_type == FileType::Ruby || file_type == FileType::Elixir {
            let name = last_word(front);
            let before = front[..front.len() - name.len()].trim_end_matches([' ', '\t']);
            if before.is_empty() || before.ends_with(['\n', '{', '(', ';', '.', '>']) {
                return verb(name);
            }
        }
        return None;
    }
    None
}

fn last_word(text: &str) -> &str {
    let start = text
        .trim_end_matches(|ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '!'))
        .len();
    &text[start..]
}

/// `get`, `GetAsync`, `postJson`, `getForObject`: the method that a name of a call starts with.
fn verb(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let method = METHODS
        .into_iter()
        .find(|method| lower.starts_with(method))?;
    let rest = lower[method.len()..].trim_start_matches('_');
    let known = [
        "async",
        "json",
        "asjson",
        "from",
        "for",
        "stringasync",
        "ok",
        "request",
        "raw",
    ];
    (rest.is_empty() || known.iter().any(|known| rest.starts_with(known))).then_some(method)
}

/// `"POST"`, `http.MethodPost`, `Method::POST`, `HttpMethod.Post`, `:post`
fn stated(argument: &str) -> Option<&'static str> {
    let word = argument.trim().trim_matches(['"', '\'']);
    let word = word.rsplit(['.', ':', '\\']).next().unwrap_or(word);
    let word = word.strip_prefix("Method").unwrap_or(word);
    let same = |method: &&str| word.eq_ignore_ascii_case(method);
    METHODS.into_iter().find(same)
}

/// `Request::builder().method("POST").uri(`, `TestRequest::get().uri(`
fn method_before(call: &str) -> Option<&'static str> {
    let from = call.rfind([';', '{', '}']).map_or(0, |at| at + 1);
    let chain = &call[from..];
    if let Some(at) = chain.rfind("method(") {
        let argument = chain[at + "method(".len()..].split(')').next();
        return stated(argument.unwrap_or(""));
    }
    let calls = chain.match_indices("()");
    let named = calls.filter_map(|(at, _)| verb(last_word(&chain[..at])));
    named.last()
}

/// The bracket that the end of the text stands in.
fn unclosed(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let floor = text.len().saturating_sub(LONGEST * 2);
    for (at, byte) in text.bytes().enumerate().rev() {
        match byte {
            b')' | b']' | b'}' => depth += 1,
            b'(' if depth == 0 => return Some(at),
            b'(' | b'[' | b'{' => depth = depth.checked_sub(1)?,
            b';' => return None,
            _ => {}
        }
        if at < floor {
            return None;
        }
    }
    None
}

/// `"server.port"` and `"${server.port:80}"` as an argument, `["server"]["port"]`.
fn keys(text: &str, push: &mut impl FnMut(String, String, RefKind, usize)) {
    let bytes = text.as_bytes();
    let mut taken = 0_usize;
    for at in memchr::memchr2_iter(b'"', b'\'', bytes) {
        if at < taken || at == 0 || !matches!(bytes[at - 1], b'(' | b'[') {
            continue;
        }
        let quote = bytes[at];
        let Some((mut key, mut end)) = word(text, at + 1, quote) else {
            continue;
        };
        // The next string of the same chain: `["server"]["port"]`, `.get("server").get("port")`
        let mut chained = false;
        while let Some((next, behind)) = following(text, end) {
            key.push('.');
            key.push_str(next);
            end = behind;
            chained = true;
        }
        taken = end;
        // `require("app.repo")`, `include("records.hrl")`
        let loads = bytes[at - 1] == b'('
            && LOADING.contains(&last_word(&text[..at - 1]).trim_end_matches('!'));
        if loads
            || !chained
                && matches!(
                    crate::domain::filetype::detect(&key),
                    crate::domain::filetype::Detection::Known(_)
                )
        {
            continue;
        }
        if (chained || key.contains('.')) && !key.starts_with('.') && !key.ends_with('.') {
            push(key, CONFIG_READ.to_owned(), RefKind::Value, at);
        }
    }
}

/// The key between quotes with dots between its parts, and the byte behind the closing quote.
fn word(text: &str, start: usize, quote: u8) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let (start, braced) = match bytes[start..].starts_with(b"${") {
        true => (start + 2, true),
        false => (start, false),
    };
    let length = bytes[start..]
        .iter()
        .take(LONGEST)
        .take_while(|&&byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'-' | b'.')
                || byte == b':' && !braced
        })
        .count();
    let key = &text[start..start + length];
    let mut end = start + length;
    if braced {
        end += memchr::memchr(b'}', bytes[end..].get(..LONGEST.min(bytes.len() - end))?)? + 1;
    }
    let plain = key.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_');
    (plain && !key.contains("..") && !key.contains("::") && bytes.get(end) == Some(&quote))
        .then(|| (key.replace(':', "."), end + 1))
}

fn following(text: &str, end: usize) -> Option<(&str, usize)> {
    let rest = text.get(end..)?;
    let inner = ["][", ").get(", "].get("]
        .iter()
        .find_map(|between| rest.strip_prefix(between))?;
    let quote = inner
        .bytes()
        .next()
        .filter(|it| matches!(it, b'"' | b'\''))?;
    let length = memchr::memchr(quote, inner.get(1..)?.as_bytes())?;
    let part = &inner[1..=length];
    let plain = !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    let behind = end + (rest.len() - inner.len()) + length + 2;
    plain.then_some((part, behind))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(file_type: FileType, source: &str) -> Vec<String> {
        let mut facts = Facts::default();
        add(file_type, false, source, &Spans::default(), &mut facts);
        let said = |it: &Ref| {
            let qualifier = it.qualifier.as_deref().unwrap_or_default();
            match qualifier.strip_prefix(ROUTE_USE) {
                Some(method) => format!("{method} {}", it.name),
                None => format!("key {}", it.name),
            }
        };
        facts.refs.iter().map(said).collect()
    }

    #[test]
    fn requests_name_their_address_and_method() {
        use FileType::{CSharp, Elixir, Go, Java, Kotlin, Php, Python, Ruby, Rust};
        for (file_type, source, expected) in [
            (Python, "r = client.get('/users/1')", "GET? /users/1"),
            (
                Python,
                "requests.post(f\"{BASE}/users/{user.id}/pets?x=1\")",
                "POST? /users/*/pets",
            ),
            (
                Python,
                "requests.delete(BASE + \"/users/\" + str(i))",
                "DELETE? /users/*",
            ),
            (
                Python,
                "client.get(\"/users/{}\".format(i))",
                "GET? /users/*",
            ),
            (
                Go,
                "http.NewRequest(\"POST\", srv.URL+\"/users\", body)",
                "POST? /users",
            ),
            (
                Go,
                "httptest.NewRequest(http.MethodPut, fmt.Sprintf(\"/users/%d\", id), nil)",
                "PUT? /users/*",
            ),
            (Go, "http.Get(ts.URL + \"/ping\")", "GET? /ping"),
            (
                Go,
                "http.NewRequestWithContext(ctx, http.MethodDelete, url+\"/a/\"+id, nil)",
                "DELETE? /a/*",
            ),
            (Ruby, "get '/users'\n", "GET? /users"),
            (
                Ruby,
                "post \"/users/#{user.id}/pets\", params: {}",
                "POST? /users/*/pets",
            ),
            (
                Php,
                "$this->getJson('/api/users/' . $user->id);",
                "GET? /api/users/*",
            ),
            (
                Php,
                "$this->json('POST', '/api/users', []);",
                "POST? /api/users",
            ),
            (
                Java,
                "mvc.perform(get(\"/owners/{id}\", 1))",
                "GET? /owners/*",
            ),
            (
                Java,
                "rest.getForObject(url + \"/owners\", Owner.class)",
                "GET? /owners",
            ),
            (Kotlin, "client.get(\"$base/users\")", ""),
            (Kotlin, "client.get(\"${base}/users/$id\")", "GET? /users/*"),
            (
                CSharp,
                "await client.GetAsync($\"/api/items/{id}\");",
                "GET? /api/items/*",
            ),
            (
                CSharp,
                "await client.PostAsJsonAsync(\"/api/items\", item);",
                "POST? /api/items",
            ),
            (
                Rust,
                "test::TestRequest::get().uri(\"/index\")",
                "GET? /index",
            ),
            (
                Rust,
                "Request::builder().method(\"POST\").uri(\"/a\")",
                "POST? /a",
            ),
            (
                Rust,
                "client.get(&format!(\"/users/{}\", id))",
                "GET? /users/*",
            ),
            (Elixir, "conn = get(conn, \"/pages\")", "GET? /pages"),
            (Elixir, "conn |> post(\"/pages\", x)", "POST? /pages"),
            (Python, "router.add('GET', '/wave', service.wave)", ""),
            (Python, "@Route.get('/wave')", ""),
            (
                Go,
                "const GetCart = \"/shop.v1.CartService/GetCart\"",
                "RPC shop.v1.CartService/GetCart",
            ),
            (
                Go,
                "const get = `-- name: GetBook :one\nSELECT 1`",
                "QUERY GetBook",
            ),
            (Go, "x := \"/a.b/c\"", ""),
            (
                Go,
                "const get = `/* name: GetBook :one */\nSELECT 1`",
                "QUERY GetBook",
            ),
            (Go, "// -- name: x", ""),
            (Go, "x := `name: GetBook :one`", ""),
            // No request
            (Python, "# client.get('/users')", ""),
            (Python, "open('/etc/hosts')", ""),
            (Python, "client.get('/static/app.js')", ""),
            (Python, "a = b / 2; c = '/'", ""),
            (Go, "x := strings.Split(\"/a/b\", s)", ""),
            (Java, "getClass().getResource(\"/a/b\")", ""),
            (Java, "char c = '/';", ""),
        ] {
            assert_eq!(named(file_type, source).join(", "), expected, "{source}");
        }
    }

    #[test]
    fn keys_are_read_as_the_file_nests_them() {
        for (source, expected) in [
            ("@Value(\"${server.port}\") int port;", "key server.port"),
            ("@Value(\"${server.port:80}\") int port;", "key server.port"),
            ("config.get('server.port')", "key server.port"),
            ("Configuration[\"Server:Port\"]", "key Server.Port"),
            ("data[\"server\"][\"port\"]", "key server.port"),
            ("data[\"server\"].get(\"port\", 1)", "key server.port"),
            ("data.get('server').get('port')", "key server.port"),
            ("data[\"server\"]", ""),
            ("x = \"server.port\"", ""),
            ("log(\"a b.c\")", ""),
            ("f(\"std::a\")", ""),
            ("require(\"app.repo\")", ""),
            ("open(\"rows.json\")", ""),
            ("f(\"...\")", ""),
            ("f(\"a.b", ""),
        ] {
            assert_eq!(
                named(FileType::Java, source).join(", "),
                expected,
                "{source}"
            );
        }
    }
}
