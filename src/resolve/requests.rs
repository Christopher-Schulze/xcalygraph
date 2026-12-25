//! Requests of clients and tests to the routes that the tree registers: `client.get("/users/1")`
//! reaches `GET /users/:id`. The address decides, a network lies between: always inferred.

use super::{Index, Resolved};
use crate::domain::facts::{NAMED_QUERY, PROCEDURE, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::{Confidence, Edge, EdgeKind};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;

/// A request of a file whose address no route file answers.
pub(super) struct Request {
    pub source: u32,
    pub line: u32,
    pub byte: u32,
    pub test: bool,
    /// Followed by `?` where only the name of the call tells it.
    pub method: Name,
    pub path: Name,
}

struct Route<'n> {
    symbol: u32,
    method: &'n str,
    parts: Vec<&'n str>,
    /// 0 for an operation of code with its whole address, 1 if no mount of its router is known,
    /// 2 for one of a contract file.
    doubt: u8,
}

fn parts(path: &str) -> Vec<&str> {
    path.split('/').filter(|part| !part.is_empty()).collect()
}

/// Whether a part of a route takes the rest of an address: `*`, `{path...}`, `<path:name>`.
fn is_rest(part: &str) -> bool {
    part.starts_with('*')
        || part.starts_with("{*")
        || part.ends_with("...}")
        || part.starts_with("<path:")
        || part.starts_with("[...")
        || part.starts_with(':') && part.ends_with(['*', '+'])
}

/// `:id`, `{id}`, `<int:id>`, `[id]`, `(?P<id>x)`
fn is_open(part: &str) -> bool {
    part.starts_with([':', '{', '<', '[', '(', '$']) || part.contains('{')
}

/// Whether a written part fits a parameter with fixed text: `:from-:to`, `{name}.json`.
fn fits(part: &str, written: &str) -> bool {
    if written == "*" {
        return true;
    }
    let mut left = written;
    let mut first = true;
    let mut rest = part;
    while !rest.is_empty() {
        let fixed = rest
            .find([':', '{', '<', '[', '(', '$'])
            .unwrap_or(rest.len());
        let (text, open) = rest.split_at(fixed);
        let Some(at) = left.find(text) else {
            return false;
        };
        if first && at > 0 {
            return false;
        }
        first = false;
        left = &left[at + text.len()..];
        let end = match open.bytes().next() {
            Some(sign @ (b'{' | b'<' | b'[' | b'(')) => {
                let close = match sign {
                    b'{' => '}',
                    b'<' => '>',
                    b'[' => ']',
                    _ => ')',
                };
                open.rfind(close).map_or(open.len(), |at| at + 1)
            }
            Some(_) => {
                let word = open[1..].find(|ch: char| !ch.is_alphanumeric() && ch != '_');
                word.map_or(open.len(), |at| at + 1)
            }
            None => 0,
        };
        rest = &open[end..];
    }
    true
}

/// Per part 0 for the written word, 1 for a parameter, 2 for the rest.
fn matching(route: &[&str], path: &[&str]) -> Option<Vec<u8>> {
    let mut ranks = Vec::with_capacity(route.len());
    for (at, part) in route.iter().enumerate() {
        if is_rest(part) {
            ranks.push(2);
            return Some(ranks);
        }
        let Some(written) = path.get(at) else {
            // `:id?`, `{id?}`
            let optional = part.trim_end_matches('}').ends_with('?');
            return (optional && at + 1 == route.len()).then_some(ranks);
        };
        ranks.push(match (is_open(part), part == written) {
            (_, true) => 0,
            (true, _) if fits(part, written) => 1,
            _ => return None,
        });
    }
    (route.len() == path.len()).then_some(ranks)
}

impl Index<'_> {
    /// The declaration that generated code stands for: the procedure of a `.proto` file by package,
    /// service and name, the query of a `.sql` file by its name.
    fn generated_from(
        &self,
        file: u32,
        request: &Request,
        known: &HashMap<(bool, &str), Vec<u32>>,
    ) -> Option<(u32, Confidence)> {
        let procedure = request.method.as_str() == PROCEDURE;
        let (service, name) = match procedure {
            true => request.path.split_once('/')?,
            false => ("", request.path.as_str()),
        };
        let mut found: Vec<u32> = known.get(&(procedure, name))?.clone();
        if procedure {
            let (package, service) = service.rsplit_once('.')?;
            found.retain(|&id| {
                let own = &self.symbols[id as usize];
                let declared = self.symbols.get(own.parent as usize);
                let stated = self
                    .surface(own.file)
                    .and_then(|surface| surface.package.as_deref());
                declared.is_some_and(|it| it.name.as_str() == service) && stated == Some(package)
            });
        }
        match found[..] {
            [] => None,
            [only] if procedure => Some((only, Confidence::Exact)),
            [only] => Some((only, Confidence::Inferred)),
            [first, ..] => {
                let files = found.iter().map(|&id| self.symbols[id as usize].file);
                let nearest = self.nearest(file, files);
                let beside = found
                    .iter()
                    .copied()
                    .find(|&id| Some(self.symbols[id as usize].file) == nearest);
                // Copies of one `.proto` file are one contract.
                let same = |id: &u32| {
                    self.symbols[*id as usize].signature == self.symbols[first as usize].signature
                };
                let any = (procedure && found.iter().all(same)).then_some(first);
                Some((beside.or(any)?, Confidence::Inferred))
            }
        }
    }

    /// The files that a script or a Dart file loads, itself included; none if it loads no file of
    /// the tree and so asks a program that runs beside it.
    fn loaded(&self, file: u32) -> Option<HashSet<u32>> {
        const MOST: usize = 2048;
        let imports = |file: u32| self.file_imports[file as usize].files.iter();
        imports(file).next()?;
        let mut seen: HashSet<u32> = HashSet::default();
        seen.insert(file);
        let mut open = vec![file];
        while let Some(file) = open.pop() {
            for &(_, target) in imports(file) {
                if seen.len() < MOST && seen.insert(target) {
                    open.push(target);
                }
            }
        }
        Some(seen)
    }

    /// Adds the relations of the requests; `others` are further addresses of an operation.
    pub(super) fn join_requests(&self, others: &[(u32, String)], resolved: &mut [Resolved]) {
        if resolved.iter().all(|it| it.requests.is_empty()) {
            return;
        }
        let own = (0_u32..).zip(&self.symbols).filter_map(|(id, symbol)| {
            (symbol.kind == SymKind::Op).then_some((id, symbol.name.as_str()))
        });
        let others = others.iter().map(|(id, name)| (*id, name.as_str()));
        let mut declared: HashMap<(bool, &str), Vec<u32>> = HashMap::default();
        for (id, symbol) in (0_u32..).zip(&self.symbols) {
            let name = symbol.name.as_str();
            match (symbol.kind, self.file_type(symbol.file)) {
                (SymKind::Method, Some(FileType::Proto)) => {
                    declared.entry((true, name)).or_default().push(id);
                }
                (SymKind::Op, Some(FileType::Sql)) => {
                    let name = name.strip_prefix("query ").unwrap_or(name);
                    declared.entry((false, name)).or_default().push(id);
                }
                _ => {}
            }
        }
        let mut routes: Vec<Route<'_>> = Vec::new();
        for (symbol, name) in own.chain(others) {
            let Some((method, path)) = name.split_once(' ') else {
                continue;
            };
            if path.starts_with('/') && super::registrations::is_method(method) {
                let own = &self.symbols[symbol as usize];
                routes.push(Route {
                    symbol,
                    method,
                    parts: parts(path),
                    doubt: match self.file_type(own.file) {
                        Some(file_type) if !file_type.is_code() => 2,
                        _ if own.signature.contains("no mount found") => 1,
                        _ => 0,
                    },
                });
            }
        }
        // By the first word; what begins with a parameter can answer everything.
        let mut by_head: HashMap<&str, Vec<usize>> = HashMap::default();
        for (at, route) in routes.iter().enumerate() {
            let head = route.parts.first().copied().unwrap_or("");
            let head = if is_open(head) || is_rest(head) {
                "*"
            } else {
                head
            };
            by_head.entry(head).or_default().push(at);
        }
        let registered: HashSet<(u32, u32)> = routes
            .iter()
            .map(|route| &self.symbols[route.symbol as usize])
            .map(|symbol| (symbol.file, symbol.line))
            .collect();
        for (file, resolved) in (0_u32..).zip(resolved) {
            let loads = matches!(
                self.file_type(file),
                Some(FileType::JavaScript | FileType::TypeScript | FileType::Dart)
            );
            let mut loaded: Option<Option<HashSet<u32>>> = None;
            for request in std::mem::take(&mut resolved.requests) {
                if matches!(request.method.as_str(), PROCEDURE | NAMED_QUERY) {
                    let target = self.generated_from(file, &request, &declared);
                    resolved
                        .edges
                        .extend(target.map(|(target, confidence)| Edge {
                            source: request.source,
                            target,
                            kind: EdgeKind::Uses,
                            confidence,
                            line: request.line,
                            byte: request.byte,
                            owner: 0,
                        }));
                    continue;
                }
                // `router.get("/users", list)` declares the route.
                if registered.contains(&(file, request.line)) {
                    continue;
                }
                let path = parts(&request.path);
                let head = path.first().copied().unwrap_or("");
                let named = [head, "*"]
                    .into_iter()
                    .take(if head == "*" { 1 } else { 2 });
                let known = named.filter_map(|head| by_head.get(head)).flatten();
                let method = request.method.trim_end_matches('?');
                let mut best: Option<(u8, Vec<u8>)> = None;
                let mut reached: Vec<u32> = Vec::new();
                for route in known.map(|&at| &routes[at]) {
                    let holder = self.symbols[route.symbol as usize].file;
                    // A test runs the program that it loads, not one beside it.
                    if request.test
                        && loads
                        && let Some(files) = loaded.get_or_insert_with(|| self.loaded(file))
                        && !files.contains(&holder)
                    {
                        continue;
                    }
                    if route.method != method && !matches!(route.method, "ANY" | "REST") {
                        continue;
                    }
                    let Some(ranks) = matching(&route.parts, &path) else {
                        continue;
                    };
                    // A route without a written word fits any address.
                    if !path.is_empty() && !ranks.contains(&0) {
                        continue;
                    }
                    let rank = (route.doubt, ranks);
                    if best.as_ref().is_none_or(|best| rank < *best) {
                        reached.clear();
                        best = Some(rank);
                    } else if best.as_ref() != Some(&rank) {
                        continue;
                    }
                    if !reached.contains(&route.symbol) {
                        reached.push(route.symbol);
                    }
                }
                // Several services can have the same address: the one beside the request counts.
                if reached.len() > 1 {
                    let files = reached.iter().map(|&id| self.symbols[id as usize].file);
                    let nearest = self.nearest(file, files);
                    reached.retain(|&id| Some(self.symbols[id as usize].file) == nearest);
                }
                let [target] = reached[..] else { continue };
                resolved.edges.push(Edge {
                    source: request.source,
                    target,
                    kind: if request.test {
                        EdgeKind::Tests
                    } else {
                        EdgeKind::Calls
                    },
                    confidence: Confidence::Inferred,
                    line: request.line,
                    byte: request.byte,
                    owner: 0,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{matching, parts};

    #[test]
    fn a_route_answers_its_addresses() {
        for (route, path, expected) in [
            ("/users/:id", "/users/1", Some(vec![0, 1])),
            ("/users/{id}", "/users/*", Some(vec![0, 1])),
            ("/users/me", "/users/me", Some(vec![0, 0])),
            ("/users/me", "/users/*", None),
            (
                "/users/<int:id>/pets",
                "/users/1/pets/",
                Some(vec![0, 1, 0]),
            ),
            ("/users", "/users/1", None),
            ("/users/:id", "/users", None),
            ("/users/:id?", "/users", Some(vec![0])),
            ("/files/*", "/files/a/b", Some(vec![0, 2])),
            ("/files/{path...}", "/files/a/b", Some(vec![0, 2])),
            ("/", "/", Some(vec![])),
            ("/:from-:to", "/1", None),
            ("/:from-:to", "/1-2", Some(vec![1])),
            ("/a/{name}.json", "/a/b.json", Some(vec![0, 1])),
            ("/a/{name}.json", "/a/b", None),
            ("/a/:id(\\d+)", "/a/1", Some(vec![0, 1])),
        ] {
            let found = matching(&parts(route), &parts(path));
            assert_eq!(found, expected, "{route} {path}");
        }
    }
}
