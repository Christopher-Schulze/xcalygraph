//! What a program registers with a framework: addresses, commands, jobs. Each registration is an
//! operation (`SymKind::Op`) that calls its handler; how routers hang in each other is stated in
//! lines that the resolver joins over files (`src/resolve/registrations.rs`).

use super::routes::signature;
use crate::domain::facts::{
    Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind, SymKind, Symbol,
};

/// A handler, a guard or a router as the source writes it, with the symbol around it.
#[derive(Clone, Default)]
pub(super) struct Named {
    pub(super) path: String,
    pub(super) scope: Option<u32>,
    pub(super) line: u32,
}

/// The lines of a file, in the order of its registrations: what stands behind a route does not
/// guard it.
#[derive(Default)]
pub(super) struct Parts {
    lines: Vec<String>,
    order: u32,
}

/// One registration.
pub(super) struct Operation<'a> {
    /// `GET`, `command`, `job`.
    pub(super) kind: &'a str,
    /// The own part of the address or name.
    pub(super) path: &'a str,
    /// The router that it is registered with.
    pub(super) holder: &'a str,
    pub(super) handler: Option<Named>,
    pub(super) guards: Vec<Named>,
    /// What else its declaration says: `alias stop`.
    pub(super) note: String,
    pub(super) lines: std::ops::Range<u32>,
}

impl Parts {
    fn next(&mut self) -> u32 {
        self.order += 1;
        self.order
    }

    fn state(&mut self, fields: &[&str]) {
        // A tab or a line break in a text of the source is no part of an address.
        if !fields.iter().any(|field| field.contains(['\t', '\n'])) {
            self.lines.push(fields.join("\t"));
        }
    }

    /// Declares the operation and returns its symbol.
    pub(super) fn operation(&mut self, facts: &mut Facts, made: Operation<'_>) -> u32 {
        let symbol = facts.symbols.len() as u32;
        facts.symbols.push(Symbol {
            kind: Some(SymKind::Op),
            name: format!("{} {}", made.kind, made.path).into(),
            line: made.lines.start,
            end_line: made.lines.end.max(made.lines.start),
            signature: signature(
                &made.note,
                made.guards
                    .iter()
                    .filter(|guard| !guard.path.starts_with('^'))
                    .map(|guard| guard.path.trim_start_matches('\'').trim_end_matches("()")),
            )
            .into(),
            exported: true,
            // A bare name of the handler means what it means there.
            parent: made.handler.as_ref().and_then(|handler| handler.scope),
            ..Symbol::default()
        });
        if let Some(handler) = &made.handler {
            refer(facts, RefKind::Call, handler, symbol);
        }
        for guard in &made.guards {
            refer(facts, RefKind::Value, guard, symbol);
        }
        let order = self.next().to_string();
        self.state(&["op", &symbol.to_string(), made.holder, &order]);
        // `^auth`: a guard of a router that this one takes back.
        for lifted in made
            .guards
            .iter()
            .filter_map(|guard| guard.path.strip_prefix('^'))
        {
            self.state(&["lift", &symbol.to_string(), lifted]);
        }
        symbol
    }

    /// The handler of an operation is the declaration that states it.
    pub(super) fn direct(&mut self, operation: u32, handler: u32, line: u32) {
        self.state(&[
            "direct",
            &operation.to_string(),
            &handler.to_string(),
            &line.to_string(),
        ]);
    }

    /// An operation whose handler is a method that the framework calls on an object of the class:
    /// `ArticlesController.show`.
    pub(super) fn member(&mut self, facts: &mut Facts, mut made: Operation<'_>) {
        let handler = made.handler.take();
        let symbol = self.operation(facts, made);
        let stated = format!("op\t{symbol}\t");
        let line = self
            .lines
            .iter_mut()
            .rev()
            .find(|line| line.starts_with(&stated));
        if let (Some(handler), Some(line)) = (handler, line) {
            line.push('\t');
            line.push_str(&handler.path);
        }
    }

    /// The template that a class gives to those that inherit it: `[Route("api/[controller]")]`.
    #[cfg(feature = "lang-csharp")]
    pub(super) fn template(&mut self, class: u32, template: &str) {
        self.state(&["template", &class.to_string(), template]);
    }

    /// A router without an own prefix takes the template of the class above it.
    #[cfg(feature = "lang-csharp")]
    pub(super) fn inherits(&mut self, holder: &str, class: &str) {
        self.state(&["inherits", holder, class]);
    }

    /// An option of the application or of a router of NestJS: `exclude`, `version`, `versioning`.
    pub(super) fn option(&mut self, kind: &str, holder: &str, value: &str) {
        self.state(&[kind, holder, value]);
    }

    /// `before_action :load, only: [:show]` of a class.
    pub(super) fn filter(&mut self, class: u32, name: &str, skips: bool, only: &str, except: &str) {
        let kind = if skips { "skip" } else { "filter" };
        self.state(&[kind, &class.to_string(), name, only, except]);
    }

    /// Something that starts an operation by its name: `do_action('init')`, `Job.perform_async`.
    pub(super) fn raise(&mut self, name: &str, scope: Option<u32>, line: u32) {
        let scope = scope.map_or(String::new(), |scope| scope.to_string());
        self.state(&["raise", name, &scope, &line.to_string()]);
    }

    /// The router of the application itself.
    pub(super) fn root(&mut self, holder: &str) {
        self.state(&["root", holder]);
    }

    /// A router that is the application itself if nothing mounts it.
    pub(super) fn either(&mut self, holder: &str) {
        self.state(&["either", holder]);
    }

    /// The prefix that a router brings itself.
    pub(super) fn own(&mut self, holder: &str, prefix: &str) {
        self.state(&["own", holder, prefix]);
    }

    /// `child` answers below `prefix` of `parent`: a router of this file.
    pub(super) fn mount(&mut self, parent: &str, prefix: &str, child: &str) {
        let order = self.next().to_string();
        self.state(&["mount", parent, prefix, &order, "=", child]);
    }

    /// What the modules of a folder export answers below the names of their folders: autoload of
    /// Fastify. Hooks of a folder run for those inside of it too if they `cascade`.
    #[cfg(feature = "lang-javascript")]
    pub(super) fn folder(&mut self, parent: &str, prefix: &str, folder: &str, cascade: bool) {
        let cascade = if cascade { "cascade" } else { "" };
        self.state(&["folder", parent, prefix, folder, cascade]);
    }

    /// The same for one that another declaration makes.
    pub(super) fn mount_named(&mut self, parent: &str, prefix: &str, child: &Named) {
        let order = self.next().to_string();
        let scope = child.scope.map_or(String::new(), |scope| scope.to_string());
        self.state(&["mount", parent, prefix, &order, &scope, &child.path]);
    }

    /// What runs before everything that `holder` registers from here on, below an address if one
    /// is given.
    pub(super) fn guard(&mut self, holder: &str, guard: &Named, below: &str) {
        let order = self.next().to_string();
        let scope = guard.scope.map_or(String::new(), |scope| scope.to_string());
        self.state(&["guard", holder, &order, &scope, &guard.path, below]);
    }

    /// What runs before everything that `holder` registers, wherever it stands.
    pub(super) fn guard_all(&mut self, holder: &str, guard: &Named) {
        let scope = guard.scope.map_or(String::new(), |scope| scope.to_string());
        self.state(&["guard", holder, "0", &scope, &guard.path, ""]);
    }

    /// The same for what stands below an address.
    pub(super) fn guard_all_below(&mut self, holder: &str, guard: &Named, below: &str) {
        let scope = guard.scope.map_or(String::new(), |scope| scope.to_string());
        self.state(&["guard", holder, "0", &scope, &guard.path, below]);
    }

    /// Others name the router by a function: a group of click.
    pub(super) fn names(&mut self, holder: &str, function: u32) {
        self.state(&["names", holder, &function.to_string()]);
    }

    /// `holder` is what callers of the function hand over, or what it returns.
    pub(super) fn function(&mut self, holder: &str, function: u32) {
        self.state(&["function", holder, &function.to_string()]);
    }

    /// `holder` is what the module exports.
    pub(super) fn export(&mut self, holder: &str, name: &str) {
        self.state(&["export", holder, name]);
    }

    /// `/` at the end of an address is a part of it.
    pub(super) fn keep_slash(&mut self) {
        if !self.lines.is_empty() {
            self.state(&["keep"]);
        }
    }

    pub(super) fn store(self, facts: &mut Facts) {
        if self.lines.iter().all(|line| line == "keep") {
            return;
        }
        let mut stated = facts.source_identities.take().map_or(Vec::new(), Vec::from);
        let kind = SourceIdentityKind::Registrations;
        let lines = self.lines.join("\n");
        match stated.iter_mut().find(|it| it.kind == kind) {
            Some(known) => {
                known.identity.push('\n');
                known.identity.push_str(&lines);
            }
            None => stated.push(SourceIdentity {
                kind,
                index: 0,
                identity: lines,
            }),
        }
        stated.sort_unstable_by_key(crate::extract::order::identity_key);
        facts.source_identities = Some(stated.into_boxed_slice());
    }
}

/// `users.Login` as a reference of the operation.
fn refer(facts: &mut Facts, kind: RefKind, named: &Named, symbol: u32) {
    // A name of the configuration is no symbol.
    if named.path.starts_with(['\'', '^']) {
        return;
    }
    // A function that a text names is found as a call is.
    let (kind, whole) = match named.path.strip_suffix("()") {
        Some(path) => (RefKind::Call, path),
        None => (kind, named.path.as_str()),
    };
    let path = whole.rsplit_once('.').or_else(|| whole.rsplit_once("::"));
    let (qualifier, name) = match path {
        Some((qualifier, name)) => (Some(qualifier.into()), name),
        None => (None, whole),
    };
    facts.refs.push(Ref {
        kind,
        name: name.into(),
        qualifier,
        scope: Some(symbol),
        line: named.line,
        arity: NO_ARITY,
        byte: NO_BYTE,
    });
}

/// What the code of a handler written in place uses belongs to its operation.
pub(super) fn adopt(
    facts: &mut Facts,
    symbol: u32,
    body: std::ops::Range<u32>,
    around: Option<u32>,
) {
    // It still sees the locals of the function around it.
    facts.symbols[symbol as usize].parent = around;
    for reference in &mut facts.refs {
        if reference.byte != NO_BYTE && body.contains(&reference.byte) && reference.scope == around
        {
            reference.scope = Some(symbol);
        }
    }
}
