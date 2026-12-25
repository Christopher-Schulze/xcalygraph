//! Joins what files state about routers and command trees (`src/extract/registrations.rs`): an
//! operation gets the address that a client writes, and what stands in front of its handler.

use super::{HashMap, HashSet, Index, NONE, Outcome, Resolved};
use crate::domain::facts::{
    FLAG_ENTRY, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentityKind, SymKind,
};
use crate::domain::filetype::FileType;
use crate::domain::graph::{Confidence, Edge, EdgeKind};
use crate::extract::routes::{CONSTANT, signature};
use std::borrow::Cow;

/// Routers inside of each other, and addresses of one operation.
const DEEPEST: usize = 12;
const MOST_ADDRESSES: usize = 8;

/// A router of a file; `*nest`, the one of a framework, belongs to none.
type Holder<'a> = (u32, &'a str);

fn holder_of(file: u32, name: &str) -> Holder<'_> {
    (if name.starts_with('*') { NONE } else { file }, name)
}

#[derive(Clone, Copy)]
struct Guard<'a> {
    order: u32,
    file: u32,
    scope: Option<u32>,
    path: &'a str,
    /// The address below which it runs, empty for every one of its router.
    below: &'a str,
}

struct Mount<'a> {
    parent: Holder<'a>,
    prefix: &'a str,
    order: u32,
    file: u32,
}

#[derive(Clone, Copy)]
struct Registered<'a> {
    symbol: u32,
    holder: Holder<'a>,
    /// Its place among the registrations of the file.
    order: u32,
    /// `ArticlesController.show`, a method that the framework calls.
    member: &'a str,
}

#[derive(Clone, Copy)]
struct Filter<'a> {
    name: &'a str,
    skips: bool,
    only: &'a str,
    except: &'a str,
}

#[derive(Default)]
struct Registrations<'a> {
    operations: Vec<Registered<'a>>,
    /// `before_action` by the class: its name, whether it is taken back, `only` and `except`.
    filters: HashMap<u32, Vec<Filter<'a>>>,
    /// Who starts an operation by its name: file, symbol and line.
    raised: Vec<(u32, &'a str, Option<u32>, u32)>,
    /// Operations and the declarations that state them: file, both symbols and the line.
    direct: Vec<(u32, u32, u32, u32)>,
    roots: HashSet<Holder<'a>>,
    either: Vec<Holder<'a>>,
    own: HashMap<Holder<'a>, &'a str>,
    /// Where a router hangs.
    mounts: HashMap<Holder<'a>, Vec<Mount<'a>>>,
    guards: HashMap<Holder<'a>, Vec<Guard<'a>>>,
    /// The router that a function gets or returns.
    functions: HashMap<u32, Holder<'a>>,
    /// The router that a function is for others.
    names: HashMap<u32, Holder<'a>>,
    exports: HashMap<(u32, &'a str), Holder<'a>>,
    keeps: Vec<u32>,
    /// Guards that an operation takes back.
    lifted: HashMap<u32, Vec<&'a str>>,
    /// What each application states for its router `*nest`: a prefix, with its file.
    applications: HashMap<&'a str, Vec<(u32, &'a str)>>,
    /// Paths of an application that stay without its prefix.
    excluded: Vec<(u32, &'a str)>,
    /// `enableVersioning()`.
    versioned: bool,
    versions: HashMap<Holder<'a>, &'a str>,
    operation_versions: HashMap<u32, &'a str>,
    /// Every router that a file registers something with.
    routers: HashSet<Holder<'a>>,
    /// Names in a file that turned out to be routers: they guard nothing.
    mounted: HashSet<(u32, &'a str)>,
}

/// An address from the root of the application, and the guards on the way.
#[derive(Clone, Default)]
struct Chain<'a> {
    /// The router of the application.
    root: Option<Holder<'a>>,
    /// With the file that states them.
    parts: Vec<(u32, &'a str)>,
    /// Each with the number of parts in front of its router.
    guards: Vec<(Guard<'a>, usize)>,
}

/// One address of an operation with what runs in front of it there.
struct Answer<'a> {
    address: String,
    guards: Vec<Guard<'a>>,
}

impl<'a> Chain<'a> {
    fn lead(&mut self, file: u32, part: &'a str) {
        self.parts.insert(0, (file, part));
        for (_, outer) in &mut self.guards {
            *outer += 1;
        }
    }
}

impl<'a> Index<'a> {
    /// The file that shares most folders with another one, if one alone does.
    pub(super) fn nearest(&self, file: u32, others: impl Iterator<Item = u32>) -> Option<u32> {
        let path = &self.input.files[file as usize].path;
        let shared = |other: u32| {
            let other = &self.input.files[other as usize].path;
            let folders = path.split('/').zip(other.split('/'));
            folders.take_while(|(own, other)| own == other).count()
        };
        let mut others: Vec<(usize, u32)> = others.map(|other| (shared(other), other)).collect();
        others.sort_unstable_by(|left, right| right.cmp(left));
        others.dedup();
        match others.as_slice() {
            [(first, _), (second, _), ..] if first == second => None,
            [(_, nearest), ..] => Some(*nearest),
            [] => None,
        }
    }

    /// Names the operations by their whole address and adds the guards of their routers.
    pub(super) fn join_registrations(&mut self, resolved: &mut [Resolved]) {
        let known = self.read_registrations(resolved);
        for &(file, source, target, line) in &known.direct {
            resolved[file as usize].edges.push(Edge {
                source,
                target,
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
                line,
                byte: NO_BYTE,
                owner: 0,
            });
        }
        let mut named: Vec<(u32, String, String)> = Vec::new();
        let mut others: Vec<(u32, String)> = Vec::new();
        for &Registered {
            symbol,
            holder,
            order,
            member,
        } in &known.operations
        {
            let mut chains = Vec::new();
            let name = self.symbols[symbol as usize].name.as_str();
            let file = self.symbols[symbol as usize].file;
            known.chains(holder, order, 0, &mut chains);
            let (kind, path) = name.split_once(' ').unwrap_or((name, ""));
            let mut notes: Vec<String> = Vec::new();
            // Without a template of the class the conventional route of ASP.NET Core answers.
            let path = match path.strip_prefix('?') {
                Some(_) if known.own.contains_key(&holder) => "",
                Some(conventional) => {
                    notes.push("by the conventional route".to_owned());
                    conventional
                }
                None => path,
            };
            let constant = path.strip_prefix('=').map(|path| {
                self.text_of(file, path)
                    .unwrap_or_else(|| format!("{{{path}}}"))
            });
            let path = constant.as_deref().unwrap_or(path);
            let (sign, keep) = match path.starts_with('/') || is_method(kind) {
                true => ('/', known.keeps.contains(&holder.0)),
                false => (' ', false),
            };
            let path = &*self.filled(file, path);
            let version = known.version(symbol, holder);
            let class = holder.1.strip_prefix("class:").unwrap_or("");
            let class = class.strip_suffix("Controller").unwrap_or(class);
            let mut answers: Vec<Answer<'a>> = Vec::new();
            for mut chain in chains {
                known.enter(self, file, &mut chain, version, path);
                let parts = chain
                    .parts
                    .iter()
                    .map(|&(file, part)| self.filled(file, part).replace("[controller]", class));
                let parts: Vec<String> = parts.collect();
                let address = join(&parts, path, sign, keep);
                let guards = chain.guards.into_iter().filter(|&(guard, outer)| {
                    let (verb, below) = match guard.below.split_once(' ') {
                        Some((verb, below)) => (verb, below),
                        None => ("", guard.below),
                    };
                    let base = join(&parts[..outer], below.trim_end_matches('*'), sign, false);
                    let rest = address.strip_prefix(base.trim_end_matches('/'));
                    (verb.is_empty() || verb == kind)
                        && (below.is_empty()
                            || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
                });
                // From the outermost router to this one; `^auth` takes back what stands above.
                let mut running: Vec<Guard<'a>> = Vec::new();
                for (guard, _) in guards {
                    match guard.path.strip_prefix('^') {
                        Some("*") => running.clear(),
                        Some(lifted) => {
                            running.retain(|it| it.path.trim_start_matches('\'') != lifted)
                        }
                        None => running.push(guard),
                    }
                }
                for lifted in known.lifted.get(&symbol).into_iter().flatten() {
                    running.retain(|it| it.path.trim_start_matches('\'') != *lifted);
                }
                running.sort_by_key(|guard| (guard.file, guard.order));
                let mut address = format!("{kind} {address}");
                // A program that gives itself no name has that of its file.
                if address == "command " {
                    let name = self.input.files[file as usize].path.rsplit('/').next();
                    address.push_str(name.and_then(|name| name.split('.').next()).unwrap_or(""));
                }
                if answers.iter().all(|it| it.address != address) {
                    answers.push(Answer {
                        address,
                        guards: running,
                    });
                }
            }
            let filters = self.member_edges(&known, symbol, member, &mut resolved[file as usize]);
            // What the routers run stands before what the registration names.
            let local = (symbol - self.base[file as usize]) as usize;
            let own = self
                .surface(file)
                .map_or("", |it| it.symbols[local].signature.as_str());
            let (note, named_guards) = match own.split_once("behind ") {
                Some((note, guards)) => (note.trim_end_matches(", "), guards),
                None => (own, ""),
            };
            if !note.is_empty() {
                notes.insert(0, note.to_owned());
            }
            let texts = |answer: &Answer<'a>| {
                let mut texts: Vec<&str> = Vec::new();
                let routers = answer.guards.iter().map(|guard| guard.path);
                let routers = routers.map(|text| text.trim_start_matches('\''));
                for text in routers
                    .chain(filters.iter().copied())
                    .chain(named_guards.split(", "))
                    .filter(|it| !it.is_empty())
                {
                    if !texts.contains(&text) {
                        texts.push(text);
                    }
                }
                texts
            };
            for guard in answers.iter().flat_map(|answer| &answer.guards) {
                self.guard_edges(symbol, *guard, &mut resolved[file as usize]);
            }
            let Some(first) = answers.first() else {
                let own = known.loose(holder).into_iter();
                let own: Vec<String> = own
                    .map(|(file, own)| {
                        self.filled(file, own.trim_start_matches(['?', '!']))
                            .into_owned()
                    })
                    .collect();
                let name = format!("{kind} {}", join(&own, path, sign, keep));
                let alone = Answer {
                    address: String::new(),
                    guards: Vec::new(),
                };
                let signature = signature(&notes.join(", "), texts(&alone).into_iter());
                let signature = stated(signature, "no mount found");
                named.push((symbol, name, signature));
                continue;
            };
            let before = texts(first);
            let mut signature = signature(&notes.join(", "), before.iter().copied());
            // Another address may have other guards.
            for other in &answers[1..] {
                others.push((symbol, other.address.clone()));
                let guards = texts(other);
                let text = match (guards == before, guards.is_empty()) {
                    (true, _) => format!("also {}", other.address),
                    (_, true) => format!("also {} behind nothing", other.address),
                    _ => format!("also {} behind {}", other.address, guards.join(" and ")),
                };
                signature = stated(signature, &text);
            }
            named.push((symbol, first.address.clone(), signature));
        }
        for (symbol, name, _) in &mut named {
            self.class_methods(
                *symbol,
                name,
                &mut resolved[self.symbols[*symbol as usize].file as usize],
            );
        }
        for &(file, name, scope, line) in &known.raised {
            let source = scope.unwrap_or(self.symbols.len() as u32 + file);
            let mut started: Vec<u32> = named
                .iter()
                .filter(|(_, stated, _)| stated == name)
                .map(|(symbol, _, _)| *symbol)
                .collect();
            // `SyncJob.perform_later` inside of the module that declares it.
            if let (true, Some(class)) = (started.is_empty(), name.strip_prefix("job ")) {
                let ends = format!("::{class}");
                let inner = named
                    .iter()
                    .filter(|(_, stated, _)| stated.starts_with("job ") && stated.ends_with(&ends));
                started.extend(inner.map(|(symbol, _, _)| *symbol));
                if started.len() > 1 {
                    started.clear();
                }
            }
            for symbol in &started {
                resolved[file as usize].edges.push(Edge {
                    source,
                    target: *symbol,
                    kind: EdgeKind::Calls,
                    confidence: Confidence::Exact,
                    line,
                    byte: NO_BYTE,
                    owner: 0,
                });
            }
        }
        for (symbol, name, signature) in named {
            let own = &mut self.symbols[symbol as usize];
            own.name = name.as_str().into();
            own.qualified = own.name;
            own.signature = signature.as_str().into();
        }
        self.join_requests(&others, resolved);
    }

    /// A class that answers does it with its methods: `get` of a Django view, `list` of a view set.
    fn class_methods(&self, symbol: u32, name: &mut String, resolved: &mut Resolved) {
        const SETS: [&str; 6] = [
            "list",
            "create",
            "retrieve",
            "update",
            "partial_update",
            "destroy",
        ];
        let Some((kind @ ("ANY" | "REST"), address)) = name.split_once(' ') else {
            return;
        };
        let set = kind == "REST";
        let handlers = resolved
            .edges
            .iter()
            .filter(|edge| edge.source == symbol && edge.kind == EdgeKind::Calls);
        let classes: Vec<(u32, u32, Confidence)> = handlers
            .filter(|edge| {
                self.symbols
                    .get(edge.target as usize)
                    .is_some_and(|it| it.kind.is_type())
            })
            .map(|edge| (edge.target, edge.line, edge.confidence))
            .collect();
        let mut verbs: Vec<String> = Vec::new();
        let mut plain = true;
        for (class, line, confidence) in classes {
            plain &= dispatches(&self.symbols[class as usize].signature);
            let file = self.symbols[class as usize].file;
            let base = self.base[file as usize];
            let count = self.surface(file).map_or(0, |it| it.symbols.len()) as u32;
            for method in base..base + count {
                let own = &self.symbols[method as usize];
                let verb = own.name.to_ascii_uppercase();
                let answers = match set {
                    true => SETS.contains(&own.name.as_str()) || own.flags & FLAG_ENTRY != 0,
                    false => crate::extract::routes::METHODS.contains(&verb.as_str()),
                };
                if own.parent != class || own.kind != SymKind::Method || !answers {
                    continue;
                }
                verbs.push(verb);
                resolved.edges.push(Edge {
                    source: symbol,
                    target: method,
                    kind: EdgeKind::Calls,
                    confidence,
                    line,
                    byte: NO_BYTE,
                    owner: 0,
                });
            }
        }
        // A base class with more than a dispatcher may answer other methods too.
        if !verbs.is_empty() && !set && plain {
            verbs.dedup();
            *name = format!("{} {address}", verbs.join("|"));
        }
    }

    /// An address with the texts of its constants; one that nothing states stays in braces.
    fn filled<'t>(&self, file: u32, text: &'t str) -> Cow<'t, str> {
        if !text.contains(CONSTANT) {
            return Cow::Borrowed(text);
        }
        let mut whole = String::new();
        for (at, part) in text.split(CONSTANT).enumerate() {
            match at % 2 {
                0 => whole.push_str(part),
                _ => match self.text_of(file, part) {
                    Some(text) => whole.push_str(&text),
                    None => whole.push_str(&format!("{{{part}}}")),
                },
            }
        }
        Cow::Owned(whole)
    }

    /// The text of a constant: `const TypeEmail = "email:send"`.
    fn text_of(&self, file: u32, path: &str) -> Option<String> {
        let Outcome::Targets(targets, _) = self.stated(file, None, path) else {
            return None;
        };
        let &[(target, _)] = targets.as_slice() else {
            return None;
        };
        let (_, value) = self
            .symbols
            .get(target as usize)?
            .signature
            .split_once('=')?;
        let value = value.trim().trim_end_matches(';');
        let quote = value
            .chars()
            .next()
            .filter(|ch| matches!(ch, '"' | '\'' | '`'))?;
        let text = value.strip_prefix(quote)?.split(quote).next()?;
        Some(text.to_owned())
    }

    /// The relations of an operation to what a router runs before it.
    fn guard_edges(&self, symbol: u32, guard: Guard<'a>, resolved: &mut Resolved) {
        if guard.path.starts_with('\'') {
            return;
        }
        let outcome = self.stated(guard.file, guard.scope, guard.path);
        let Outcome::Targets(targets, _) = outcome else {
            return;
        };
        let line = self.symbols[symbol as usize].line;
        for (target, confidence) in targets {
            let known = resolved
                .edges
                .iter()
                .any(|edge| edge.source == symbol && edge.target == target);
            // A router in the same place is mounted, not run.
            let runs = self
                .symbols
                .get(target as usize)
                .is_some_and(|it| it.kind.is_callable() || it.kind.is_type());
            if !known && runs && target != symbol {
                resolved.edges.push(Edge {
                    source: symbol,
                    target,
                    kind: EdgeKind::Uses,
                    confidence,
                    line,
                    byte: NO_BYTE,
                    owner: 0,
                });
            }
        }
    }

    /// The relations to a method that the framework calls on an object, and to the filters of its
    /// class. Returns the names of the filters.
    fn member_edges(
        &self,
        known: &Registrations<'a>,
        symbol: u32,
        member: &'a str,
        resolved: &mut Resolved,
    ) -> Vec<&'a str> {
        let Some((class, method)) = member.rsplit_once('.') else {
            return Vec::new();
        };
        let own = &self.symbols[symbol as usize];
        // The names of Rails and Play are whole.
        let whole = matches!(
            self.file_type(own.file),
            Some(FileType::Ruby | FileType::Text)
        );
        let types = |class: &str| {
            let found = self.resolve_type(own.file, None, None, class);
            found.and_then(|(types, _)| types.first().copied())
        };
        let near = (!whole).then(|| types(class)).flatten();
        // `class Admin::UsersController` in a module that is no declaration of its own.
        let nested = whole && class.matches("::").count() < 6;
        let class = near
            .or_else(|| self.class_named(own.file, class))
            .or_else(|| nested.then(|| types(class)).flatten());
        let Some(class) = class else {
            return Vec::new();
        };
        let mut edge = |target: u32, kind: EdgeKind| {
            resolved.edges.push(Edge {
                source: symbol,
                target,
                kind,
                confidence: Confidence::Exact,
                line: own.line,
                byte: NO_BYTE,
                owner: 0,
            });
        };
        for target in self.members(class, method) {
            edge(target, EdgeKind::Calls);
        }
        // Filters of the classes above run first.
        let mut running: Vec<&'a str> = Vec::new();
        for owner in self.declaring_types(class).into_iter().rev() {
            for filter in known.filters.get(&owner).into_iter().flatten() {
                let names = |list: &str| list.split(',').any(|name| name == method);
                let applies = if filter.only.is_empty() {
                    !names(filter.except)
                } else {
                    names(filter.only)
                };
                if !applies {
                    continue;
                }
                running.retain(|name| *name != filter.name);
                if !filter.skips {
                    running.push(filter.name);
                }
            }
        }
        for name in &running {
            for target in self.members(class, name) {
                edge(target, EdgeKind::Uses);
            }
        }
        running
    }

    /// The one class of that name: Rails loads classes by their name from anywhere, the
    /// configuration of Play names those of Scala and Java.
    fn class_named(&self, file: u32, class: &str) -> Option<u32> {
        let own = self.file_type(file);
        let class = class.replace('.', "::");
        let last = class.rsplit("::").next().unwrap_or(&class);
        let known = self.by_name.get(last).into_iter().flatten().copied();
        let found = known.filter(|&it| {
            let it = &self.symbols[it as usize];
            let other = self.file_type(it.file);
            let reached = match own {
                Some(FileType::Text) => {
                    matches!(
                        other,
                        Some(FileType::Scala | FileType::Java | FileType::Kotlin)
                    )
                }
                own => own == other,
            };
            it.kind.is_type() && reached
        });
        let named = |it: &u32| self.symbols[*it as usize].qualified.replace('.', "::");
        let found: Vec<(u32, String)> = found.map(|it| (it, named(&it))).collect();
        let ends = format!("::{class}");
        // `ArticlesController` is not the one of a module beside it.
        let shortest = found
            .iter()
            .filter(|(_, whole)| *whole == class || whole.ends_with(&ends))
            .map(|(_, whole)| whole.matches("::").count())
            .min()?;
        let mut found = found.iter().filter(|(_, whole)| {
            (*whole == class || whole.ends_with(&ends)) && whole.matches("::").count() == shortest
        });
        let first = found.next();
        first.filter(|_| found.next().is_none()).map(|(it, _)| *it)
    }

    /// What a name of a file means.
    fn stated(&self, file: u32, scope: Option<u32>, path: &str) -> Outcome {
        let split = path.rsplit_once('.').or_else(|| path.rsplit_once("::"));
        let (qualifier, name) = match split {
            Some((qualifier, name)) => (Some(qualifier.into()), name),
            None => (None, path),
        };
        let reference = Ref {
            kind: RefKind::Value,
            name: name.into(),
            qualifier,
            scope,
            line: u32::MAX,
            arity: NO_ARITY,
            byte: NO_BYTE,
        };
        self.resolve_ref(file, &self.file_imports[file as usize], &reference)
    }

    fn read_registrations(&self, resolved: &[Resolved]) -> Registrations<'a> {
        let called: HashSet<u32> = resolved
            .iter()
            .flat_map(|file| &file.edges)
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| edge.target)
            .collect();
        let mut known = Registrations::default();
        let mut named: Vec<(u32, [&'a str; 5])> = Vec::new();
        let mut folders: Vec<(Holder<'a>, [&'a str; 3])> = Vec::new();
        let mut templates: HashMap<u32, &'a str> = HashMap::default();
        let mut inherits: Vec<(Holder<'a>, &'a str)> = Vec::new();
        for file in 0..self.input.files.len() as u32 {
            let Some(lines) = self
                .surface(file)
                .and_then(|surface| surface.source_identity(SourceIdentityKind::Registrations, 0))
            else {
                continue;
            };
            let base = self.base[file as usize];
            for line in lines.lines() {
                let mut fields = line.split('\t');
                let kind = fields.next().unwrap_or("");
                let mut field = || fields.next().unwrap_or("");
                match kind {
                    "op" => {
                        let (symbol, holder_name, order) = (field(), field(), field());
                        if let (Ok(symbol), Ok(order)) = (symbol.parse::<u32>(), order.parse()) {
                            known.operations.push(Registered {
                                symbol: base + symbol,
                                holder: holder_of(file, holder_name),
                                order,
                                member: field(),
                            });
                            known.routers.insert(holder_of(file, holder_name));
                        }
                    }
                    "root" => {
                        known.roots.insert(holder_of(file, field()));
                    }
                    "either" => known.either.push(holder_of(file, field())),
                    "own" => {
                        let holder = holder_of(file, field());
                        known.routers.insert(holder);
                        let prefix = field();
                        if holder.0 == NONE {
                            let stated = known.applications.entry(holder.1).or_default();
                            stated.push((file, prefix));
                        } else {
                            known.own.insert(holder, prefix);
                        }
                    }
                    "direct" => {
                        let stated = [field(), field(), field()].map(str::parse::<u32>);
                        if let [Ok(operation), Ok(handler), Ok(line)] = stated {
                            let own = (file, base + operation, base + handler, line);
                            known.direct.push(own);
                        }
                    }
                    "lift" => {
                        if let Ok(symbol) = field().parse::<u32>() {
                            known.lifted.entry(base + symbol).or_default().push(field());
                        }
                    }
                    "template" => {
                        if let Ok(class) = field().parse::<u32>() {
                            templates.insert(base + class, field());
                        }
                    }
                    "inherits" => inherits.push((holder_of(file, field()), field())),
                    "exclude" => {
                        field();
                        known.excluded.push((file, field()));
                    }
                    "versioning" => known.versioned = true,
                    "version" => {
                        let holder = field();
                        match holder
                            .strip_prefix("op:")
                            .and_then(|it| it.parse::<u32>().ok())
                        {
                            Some(symbol) => {
                                known.operation_versions.insert(base + symbol, field());
                            }
                            None => {
                                known.versions.insert(holder_of(file, holder), field());
                            }
                        }
                    }
                    "mount" => {
                        let stated = [field(), field(), field(), field(), field()];
                        known.routers.insert(holder_of(file, stated[0]));
                        named.push((file, stated));
                    }
                    "folder" => {
                        let holder = holder_of(file, field());
                        folders.push((holder, [field(), field(), field()]));
                    }
                    "guard" => {
                        let holder = holder_of(file, field());
                        let (order, scope) = (field(), field());
                        known.guards.entry(holder).or_default().push(Guard {
                            order: order.parse().unwrap_or(0),
                            file,
                            scope: scope.parse().ok(),
                            path: field(),
                            below: field(),
                        });
                    }
                    "function" => {
                        let holder = holder_of(file, field());
                        if let Ok(function) = field().parse::<u32>() {
                            known.functions.insert(base + function, holder);
                        }
                    }
                    "names" => {
                        let holder = holder_of(file, field());
                        if let Ok(function) = field().parse::<u32>() {
                            known.names.insert(base + function, holder);
                        }
                    }
                    "export" => {
                        let holder = holder_of(file, field());
                        known.exports.insert((file, field()), holder);
                    }
                    "filter" | "skip" => {
                        if let Ok(class) = field().parse::<u32>() {
                            let filters = known.filters.entry(base + class).or_default();
                            filters.push(Filter {
                                name: field(),
                                skips: kind == "skip",
                                only: field(),
                                except: field(),
                            });
                        }
                    }
                    "raise" => {
                        let (name, scope, line) = (field(), field(), field());
                        let scope = scope.parse::<u32>().ok().map(|scope| base + scope);
                        known
                            .raised
                            .push((file, name, scope, line.parse().unwrap_or(1)));
                    }
                    "keep" => known.keeps.push(file),
                    _ => {}
                }
            }
        }
        for (file, [parent, prefix, order, scope, child]) in named {
            let Some(parent) = self.holder(&known, holder_of(file, parent)) else {
                continue;
            };
            let mount = Mount {
                parent,
                prefix,
                order: order.parse().unwrap_or(0),
                file,
            };
            let path = child;
            let child = match scope {
                "=" => Some(holder_of(file, child)),
                scope => self.router(&known, file, scope.parse().ok(), child),
            };
            if let Some(child) = child {
                if scope != "=" {
                    known.mounted.insert((file, path));
                }
                known.mounts.entry(child).or_default().push(mount);
            }
        }
        for (holder, above) in inherits {
            let class = self.resolve_type(holder.0, None, None, above);
            let class = class.and_then(|(types, _)| types.first().copied());
            let lines = class.map(|class| self.declaring_types(class));
            let template = lines
                .into_iter()
                .flatten()
                .find_map(|class| templates.get(&class));
            if let Some(template) = template {
                known.own.insert(holder, template);
            }
        }
        for (parent, [prefix, folder, cascade]) in folders {
            self.mount_folder(&mut known, parent, prefix, folder, cascade == "cascade");
        }
        for holder in std::mem::take(&mut known.roots) {
            if let Some(holder) = self.holder(&known, holder) {
                known.roots.insert(holder);
            }
        }
        // `app.mount("/sub", sub)`: an application inside of another one.
        let mounts = &known.mounts;
        known.roots.retain(|holder| !mounts.contains_key(holder));
        for at in 0..known.operations.len() {
            let holder = known.operations[at].holder;
            if let Some(other) = self.holder(&known, holder) {
                known.operations[at].holder = other;
            }
        }
        for holder in std::mem::take(&mut known.either) {
            // What a function returns starts there if somebody calls it.
            let maker = known.functions.iter().find(|(_, made)| **made == holder);
            let exported = known.exports.values().any(|made| *made == holder);
            let used = exported || maker.is_none_or(|(function, _)| called.contains(function));
            if used && !known.mounts.contains_key(&holder) {
                known.roots.insert(holder);
            }
        }
        known
    }

    /// Every module below a folder answers below the names of its folders; `autohooks` states what
    /// runs before those beside it.
    fn mount_folder(
        &self,
        known: &mut Registrations<'a>,
        parent: Holder<'a>,
        prefix: &'a str,
        folder: &str,
        cascade: bool,
    ) {
        let folder_of = |path: &'a str| path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let above = folder_of(&self.input.files[parent.0 as usize].path);
        let start = match above.is_empty() {
            true => format!("{}/", folder.trim_matches(['.', '/'])),
            false => format!("{above}/{}/", folder.trim_matches(['.', '/'])),
        };
        let mut plugins: Vec<(Holder<'a>, &'a str, bool)> = Vec::new();
        for (&(file, name), &holder) in &known.exports {
            let path: &'a str = &self.input.files[file as usize].path;
            if let Some(inner) = path
                .strip_prefix(start.as_str())
                .filter(|_| name == "default")
            {
                let stem = inner.rsplit('/').next().unwrap_or(inner);
                plugins.push((holder, folder_of(inner), stem.starts_with("autohooks.")));
            }
        }
        plugins.sort_unstable();
        for &(hooks, around, _) in plugins.iter().filter(|(_, _, hooks)| *hooks) {
            let guards = known.guards.get(&hooks).cloned().unwrap_or_default();
            for &(holder, folder, _) in plugins.iter().filter(|(_, _, hooks)| !hooks) {
                let below = around.is_empty()
                    || folder
                        .strip_prefix(around)
                        .is_some_and(|rest| rest.starts_with('/'));
                if folder == around || cascade && below {
                    known.guards.entry(holder).or_default().extend(&guards);
                }
            }
        }
        let mount = |parent, prefix| Mount {
            parent,
            prefix,
            order: u32::MAX,
            file: NONE,
        };
        // The prefix of the registration stands in front.
        let mut above = parent;
        if !prefix.is_empty() {
            above = (parent.0, prefix);
            known
                .mounts
                .entry(above)
                .or_default()
                .push(mount(parent, prefix));
        }
        for (holder, folder, _) in plugins {
            known
                .mounts
                .entry(holder)
                .or_default()
                .push(mount(above, folder));
        }
    }

    /// A router of the file itself, or of another one by its name: `@rootCmd`.
    fn holder(&self, known: &Registrations<'a>, holder: Holder<'a>) -> Option<Holder<'a>> {
        match holder.1.strip_prefix('@') {
            Some(path) => self.router(known, holder.0, None, path),
            None => Some(holder),
        }
    }

    /// The file of a Python module that a text names: `shop.urls`.
    fn module_named(&self, from: u32, module: &str) -> Option<u32> {
        let path = module.replace('.', "/");
        let ends = [format!("{path}.py"), format!("{path}/__init__.py")];
        let found = (0_u32..).zip(self.input.files).filter(|(_, file)| {
            ends.iter().any(|end| {
                let before = file.path.strip_suffix(end.as_str());
                before.is_some_and(|before| before.is_empty() || before.ends_with('/'))
            })
        });
        // Two projects of one repository may have a module of that name each.
        self.nearest(from, found.map(|(file, _)| file))
    }

    /// The router that a name of a file means.
    fn router(
        &self,
        known: &Registrations<'a>,
        file: u32,
        scope: Option<u32>,
        path: &str,
    ) -> Option<Holder<'a>> {
        // `app.use('/api', require('./api'))`
        if let Some(module) = path.strip_prefix("require:") {
            let module = self.js_module(file, module)?;
            return known.exports.get(&(module, "default")).copied();
        }
        if let Some(module) = path.strip_prefix("module:") {
            let holder = (self.module_named(file, module)?, "urlpatterns");
            return Some(holder);
        }
        // `api.MapOrders()` of C#: a method that extends the router.
        if self.file_type(file) == Some(FileType::CSharp) && !path.contains('.') {
            let named = self.by_name.get(path).into_iter().flatten().copied();
            let own = |symbol: &u32| {
                let other = self.symbols[*symbol as usize].file;
                self.dotnet_projects.same(file, other)
            };
            let mut found: Vec<u32> = named
                .filter(|&symbol| {
                    let symbol = &self.symbols[symbol as usize];
                    symbol.kind == SymKind::Method && symbol.signature.contains("(this ")
                })
                .collect();
            if found.iter().any(own) {
                found.retain(own);
            }
            match found.as_slice() {
                [] => {}
                [found] => return known.functions.get(found).copied(),
                _ => return None,
            }
        }
        // `-> /v1/posts v1.post.PostRouter` of Play
        if self.file_type(file) == Some(FileType::Text) {
            return known.names.get(&self.class_named(file, path)?).copied();
        }
        let Outcome::Targets(targets, Confidence::Exact) = self.stated(file, scope, path) else {
            // `export default Router().use(..)` has no name that an import could reach.
            let imports = self.surface(file)?.imports.iter();
            let line = imports
                .filter(|import| {
                    import.alias.as_deref() == Some(path)
                        || import.names.iter().any(|name| **name == *path)
                })
                .map(|import| import.line)
                .next()?;
            let files = &self.file_imports[file as usize].files;
            let (_, module) = files.iter().find(|(stated, _)| *stated == line)?;
            return known.exports.get(&(*module, "default")).copied();
        };
        let &[(target, _)] = targets.as_slice() else {
            return None;
        };
        let Some(symbol) = self.symbols.get(target as usize) else {
            let module = target - self.symbols.len() as u32;
            return known.exports.get(&(module, "default")).copied();
        };
        if let Some(&holder) = known
            .functions
            .get(&target)
            .or_else(|| known.names.get(&target))
        {
            return Some(holder);
        }
        let name = symbol.name.as_str();
        let exported = known.exports.get(&(symbol.file, name)).copied();
        exported.or_else(|| {
            let variable = matches!(symbol.kind, SymKind::Var | SymKind::Const);
            let holder = (symbol.file, name);
            let stated = known.routers.contains(&holder) || known.roots.contains(&holder);
            (variable && symbol.parent == NONE && stated).then_some(holder)
        })
    }
}

impl<'a> Registrations<'a> {
    fn version(&self, symbol: u32, holder: Holder<'a>) -> Option<&'a str> {
        let own = self.operation_versions.get(&symbol);
        let stated = own.or_else(|| self.versions.get(&holder)).copied();
        stated.filter(|_| self.versioned)
    }

    /// Puts what its application states in front of the way to an operation. A repository with
    /// several applications has one prefix for each: the nearest one counts.
    fn enter(
        &self,
        index: &Index<'a>,
        file: u32,
        chain: &mut Chain<'a>,
        version: Option<&'a str>,
        path: &str,
    ) {
        let Some((name, stated)) = chain
            .root
            .and_then(|(_, name)| self.applications.get_key_value(name))
        else {
            if let Some(version) = version {
                chain.lead(file, version);
            }
            return;
        };
        let nearest = |file: u32| index.nearest(file, stated.iter().map(|(file, _)| *file));
        let application = match stated.as_slice() {
            [(only, _)] => Some(*only),
            _ => nearest(file),
        };
        if stated.len() > 1 {
            chain
                .guards
                .retain(|(guard, _)| nearest(guard.file) == application);
        }
        if let Some(version) = version {
            chain.lead(file, version);
        }
        let own: Vec<String> = chain
            .parts
            .iter()
            .map(|(_, part)| (*part).to_owned())
            .collect();
        let whole = join(&own, path, '/', false);
        let excluded = self.excluded.iter().any(|(other, path)| {
            Some(*other) == application && whole.trim_start_matches('/') == path.trim_matches('/')
        });
        let prefix = stated.iter().find(|(file, _)| Some(*file) == application);
        if let Some(&(file, prefix)) = prefix.filter(|_| !excluded && !name.is_empty()) {
            chain.lead(file, prefix);
        }
    }

    /// What is known of the way to a router that hangs in no application.
    fn loose(&self, holder: Holder<'a>) -> Vec<(u32, &'a str)> {
        let mut parts = Vec::new();
        let mut holder = holder;
        for _ in 0..DEEPEST {
            parts.extend(self.own.get(&holder).map(|own| (holder.0, *own)));
            let Some(mount) = self.mounts.get(&holder).and_then(|mounts| mounts.first()) else {
                break;
            };
            parts.push((mount.file, mount.prefix));
            holder = mount.parent;
        }
        parts.reverse();
        parts
    }

    /// The ways from a root of the application to a router, with the guards that stand before
    /// `order` in each.
    fn chains(&self, holder: Holder<'a>, order: u32, depth: usize, found: &mut Vec<Chain<'a>>) {
        if depth > DEEPEST || found.len() >= MOST_ADDRESSES {
            return;
        }
        let guards = self.guards.get(&holder).into_iter().flatten();
        let guards: Vec<Guard<'a>> = guards
            .filter(|guard| {
                guard.order < order && !self.mounted.contains(&(guard.file, guard.path))
            })
            .copied()
            .collect();
        let own = self.own.get(&holder).copied();
        if self.roots.contains(&holder) {
            let parts: Vec<(u32, &str)> = own
                .filter(|own| !own.starts_with('?'))
                .map(|own| (holder.0, own))
                .into_iter()
                .collect();
            let guards = guards.iter().map(|&guard| (guard, parts.len())).collect();
            let root = Some(holder);
            found.push(Chain {
                root,
                parts,
                guards,
            });
        }
        for mount in self.mounts.get(&holder).into_iter().flatten() {
            let mut above = Vec::new();
            // What another file registers has no order beside the guards of this one.
            let order = if mount.file == mount.parent.0 {
                mount.order
            } else {
                u32::MAX
            };
            self.chains(mount.parent, order, depth + 1, &mut above);
            for mut chain in above {
                // Flask: a prefix of the registration replaces the own one.
                let replaced = mount.prefix.strip_prefix('!');
                chain
                    .parts
                    .push((mount.file, replaced.unwrap_or(mount.prefix)));
                let own = own.filter(|_| replaced.is_none());
                chain
                    .parts
                    .extend(own.map(|own| (holder.0, own.trim_start_matches('?'))));
                let outer = chain.parts.len();
                chain
                    .guards
                    .extend(guards.iter().map(|&guard| (guard, outer)));
                if found.len() < MOST_ADDRESSES {
                    found.push(chain);
                }
            }
        }
    }
}

/// Whether the bases of a view hand requests to its methods and answer nothing themselves:
/// `class Articles(LoginRequiredMixin, APIView)`.
fn dispatches(signature: &str) -> bool {
    let bases = signature.split_once('(').map_or("", |(_, bases)| bases);
    let bases = bases.split(')').next().unwrap_or("");
    bases.split(',').map(str::trim).all(|base| {
        let name = base.rsplit('.').next().unwrap_or(base);
        matches!(
            name,
            "View" | "APIView" | "MethodView" | "Resource" | "GenericAPIView"
        ) || name.ends_with("Mixin") && !base.contains("mixins.") && !base.ends_with("ModelMixin")
    })
}

fn stated(before: String, text: &str) -> String {
    if before.is_empty() {
        return text.to_owned();
    }
    format!("{before}, {text}")
}

/// Whether the kind of an operation is a method of HTTP.
pub(super) fn is_method(kind: &str) -> bool {
    matches!(kind, "ANY" | "REST" | "WS") || crate::extract::routes::METHODS.contains(&kind)
}

/// `/api` and `/users/` and `/:id` make `/api/users/:id`; the words of a command tree have a blank
/// between them.
fn join(parts: &[String], own: &str, sign: char, keep: bool) -> String {
    let mut whole = String::new();
    for part in parts.iter().map(String::as_str).chain([own]) {
        let inner = part.trim_matches(sign);
        // `catch 404` below `/` is no address.
        let address = sign == ' ' && inner.starts_with('/');
        if !inner.is_empty() && !address {
            if sign == '/' || !whole.is_empty() {
                whole.push(sign);
            }
            whole.push_str(inner);
        }
    }
    if sign == '/' && (whole.is_empty() || keep && own.ends_with('/')) {
        whole.push('/');
    }
    whole
}

#[cfg(test)]
mod tests {
    use super::join;

    #[test]
    fn parts_make_one_address() {
        for (parts, own, sign, keep, whole) in [
            (
                vec!["/api", "/users/"],
                "/:id",
                '/',
                false,
                "/api/users/:id",
            ),
            (vec!["", "/"], "/", '/', false, "/"),
            (vec!["/api"], "/", '/', false, "/api"),
            (vec!["/api"], "/", '/', true, "/api/"),
            (vec![], "health", '/', false, "/health"),
            (vec!["task", ""], "cancel", ' ', false, "task cancel"),
        ] {
            let parts: Vec<String> = parts.into_iter().map(str::to_owned).collect();
            assert_eq!(join(&parts, own, sign, keep), whole);
        }
    }
}
