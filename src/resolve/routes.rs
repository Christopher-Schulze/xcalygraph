//! Which file-based route a written path reaches (`docs/documentation.md`, Facts, Framework
//! routes). A path only reaches routes of its own application, and as the routers decide: a
//! fixed segment wins over `[id]`, and `[id]` over `[...rest]`.

use super::{Index, Input, Outcome};
use crate::domain::facts::{Ref, SourceIdentityKind, SymKind};
use crate::domain::graph::Confidence;
use crate::extract::routes;

/// Names of a leading segment that holds the language: `app/[locale]/login` answers `/login`,
/// which the middleware rewrites, and `/de/login`.
const LANGUAGES: [&str; 5] = ["[locale]", "[lang]", "[lng]", "[language]", "[[locale]]"];

/// The routes of one application.
pub(super) struct Application<'a> {
    /// Its folder with a trailing `/`, empty for the root.
    root: String,
    routes: Vec<Route<'a>>,
}

struct Route<'a> {
    /// `GET`, `api` or `page`.
    kind: &'a str,
    path: Vec<&'a str>,
    symbol: u32,
}

/// The applications of the project, the deepest folder first.
pub(super) fn applications<'a>(input: &'a Input<'a>) -> Vec<Application<'a>> {
    let mut found: Vec<Application<'a>> = Vec::new();
    let mut first = 0;
    let mut operations: Vec<(u32, &str, &str)> = Vec::new();
    for (record, surface) in input.files.iter().zip(input.surfaces) {
        let symbols = surface.as_ref().map_or(&[][..], |surface| &surface.symbols);
        // Addresses that code registers follow the code, not the folders.
        let registered = surface.as_ref().is_some_and(|surface| {
            surface
                .source_identity(SourceIdentityKind::Registrations, 0)
                .is_some()
        });
        for (symbol, at) in symbols.iter().zip(first..) {
            if symbol.kind() == SymKind::Op && !registered {
                operations.push((at, symbol.name.as_str(), &record.path));
            }
        }
        first += symbols.len() as u32;
    }
    for (symbol, name, path) in operations {
        let Some((kind, route)) = name.split_once(" /") else {
            continue;
        };
        let served = matches!(kind, "page" | "api") || routes::METHODS.contains(&kind);
        let Some(root) = routes::application(path).filter(|_| served) else {
            continue;
        };
        let route = Route {
            kind,
            path: route.split('/').filter(|part| !part.is_empty()).collect(),
            symbol,
        };
        match found.iter_mut().find(|it| it.root == root) {
            Some(application) => application.routes.push(route),
            None => found.push(Application {
                root: root.to_owned(),
                routes: vec![route],
            }),
        }
    }
    found.sort_by(|a, b| {
        b.root
            .len()
            .cmp(&a.root.len())
            .then_with(|| a.root.cmp(&b.root))
    });
    found
}

/// Whether a segment may be the language: `de`, `en-US` or a substitution.
fn is_language(segment: &str) -> bool {
    segment == "*" || segment.len() == 2 || segment.as_bytes().get(2) == Some(&b'-')
}

/// How a route matches a path, whose language may be left out.
fn reaching(route: &[&str], path: &[&str]) -> Option<Vec<u8>> {
    match route.split_first() {
        Some((first, rest)) if LANGUAGES.contains(first) => matching(rest, path).or_else(|| {
            let (language, path) = path.split_first()?;
            matching(rest, path).filter(|_| is_language(language))
        }),
        _ => matching(route, path),
    }
}

/// How a route matches a path: per segment 0 for a fixed one, 1 for `[id]`, 2 for the rest.
fn matching(route: &[&str], path: &[&str]) -> Option<Vec<u8>> {
    let mut ranks = Vec::with_capacity(route.len());
    for (at, segment) in route.iter().enumerate() {
        if segment.starts_with("[[...") {
            ranks.push(2);
            return Some(ranks);
        }
        let written = *path.get(at)?;
        if segment.starts_with("[...") {
            ranks.push(2);
            return Some(ranks);
        }
        // `[id]`, `@[user]`
        if let Some((fixed, _)) = segment.split_once('[') {
            if written != "*" && !written.starts_with(fixed) {
                return None;
            }
            ranks.push(1);
        } else if *segment == written {
            ranks.push(0);
        } else {
            return None;
        }
    }
    (route.len() == path.len()).then_some(ranks)
}

impl Index<'_> {
    /// The route that a path of the file reaches for its purpose (`facts::ROUTE_USE`).
    pub(super) fn route_use(&self, file: u32, reference: &Ref, purpose: &str) -> Outcome {
        if self.applications.is_empty() {
            return Outcome::External;
        }
        let from = &*self.input.files[file as usize].path;
        let path: Vec<&str> = reference
            .name
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let certain = !purpose.ends_with('?');
        let purpose = purpose.trim_end_matches('?');
        for application in &self.applications {
            if !from.starts_with(application.root.as_str()) {
                continue;
            }
            let answers = |route: &&Route<'_>| match purpose {
                "" => true,
                "page" => route.kind == "page",
                method => route.kind == method || route.kind == "api",
            };
            let mut best: Option<Vec<u8>> = None;
            let mut reached: Vec<&Route<'_>> = Vec::new();
            for route in application.routes.iter().filter(answers) {
                let Some(ranks) = reaching(&route.path, &path) else {
                    continue;
                };
                // Any text with a slash fits `/[...slug]`; it needs a use that says "path".
                if purpose.is_empty() && !ranks.contains(&0) {
                    continue;
                }
                if best.as_ref().is_none_or(|best| ranks < *best) {
                    reached.clear();
                    best = Some(ranks);
                    reached.push(route);
                } else if best.as_ref() == Some(&ranks) {
                    reached.push(route);
                }
            }
            let chosen = match reached.as_slice() {
                [] => continue,
                [route] => *route,
                // `GET` and `POST` of one file: the use does not say which.
                several => match several.iter().find(|route| route.kind == "page") {
                    Some(page) => *page,
                    None => return Outcome::External,
                },
            };
            let confidence = if certain && !purpose.is_empty() {
                Confidence::Exact
            } else {
                Confidence::Inferred
            };
            return Outcome::Targets(smallvec::smallvec![(chosen.symbol, confidence)], confidence);
        }
        Outcome::External
    }
}
