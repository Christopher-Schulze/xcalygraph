//! What a value name of an OCaml file means. The language decides it by the text alone: the last
//! binding in front of the use wins, where `open M` binds all names of `M`. The walk notes for each
//! use which opened modules come first and which definition of the file stands behind them; the
//! resolver knows the modules of other files (`crate::resolve::ocaml`).

use super::engine::Parsed;
use crate::domain::facts::{NO_ARITY, Ref, RefKind, SourceIdentity, SourceIdentityKind};
use crate::domain::hash::{FastMap, FastSet};
use tree_sitter::Node;

/// What a name is bound to.
#[derive(Clone)]
enum Bound {
    /// A parameter or a value of an expression.
    Local(String),
    /// A definition of the file by its place in the symbol table.
    Symbol(String, u32),
    /// `open M` with the number of the environment behind it.
    Open(u32),
    /// A module with a body, by its place in the symbol table.
    Module(String, u32),
    /// `module M = Path`, also of a functor that is applied.
    Alias(String, String),
    /// The parameter of a functor: its type decides, no definition does.
    Unknown(String),
}

/// Adds two file-level identities. `OcamlDeclarations`, seen by other files: `V module name symbol`,
/// `M module name symbol`, `A module name reference` and `I module reference` (`include`) in the
/// order of the file, where the module is a symbol or `-` for the file, and `E environment parent
/// reference` for each `open`. `CallArguments`: `byte range base path` per use.
///
/// A reference is `from>to|base|Path.To`: the opens from one environment down to another one come
/// first, then the base, `#symbol`, `/` for a module of another file or `!` for something else.
pub(super) fn post_parse(source: &[u8], root: Node, parsed: &mut Parsed, _: bool) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    part_bindings(text, root, parsed);
    let mut places: FastMap<(usize, &str), u32> = FastMap::default();
    for (at, (symbol, span)) in parsed.facts.symbols.iter().zip(&parsed.spans).enumerate() {
        places
            .entry((span.0, symbol.name.as_str()))
            .or_insert(at as u32);
    }
    // Names that `declared_names` adds, as in `let first, second = 1, 2`, have no span.
    let named: FastMap<(u32, &str), u32> = parsed
        .facts
        .symbols
        .iter()
        .enumerate()
        .skip(parsed.spans.len())
        .map(|(at, symbol)| ((symbol.line, symbol.name.as_str()), at as u32))
        .collect();
    let mut walk = Walk {
        text,
        places,
        named,
        bound: Vec::new(),
        environment: 0,
        environments: 1,
        lines: Vec::new(),
        uses: Vec::new(),
    };
    walk.items(root, None);
    let (lines, uses) = (walk.lines, walk.uses);
    add_uses(text, &uses, parsed);
    let mut resolutions: Vec<String> = uses
        .iter()
        .map(|used| format!("{}\t{}", used.byte, used.reference))
        .collect();
    resolutions.sort_unstable();
    resolutions.dedup();
    let facts = &mut parsed.facts;
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    for (kind, lines) in [
        (SourceIdentityKind::OcamlDeclarations, lines),
        (SourceIdentityKind::CallArguments, resolutions),
    ] {
        if !lines.is_empty() {
            identities.push(SourceIdentity {
                kind,
                index: 0,
                identity: lines.join("\n"),
            });
        }
    }
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    if !identities.is_empty() {
        facts.source_identities = Some(identities.into_boxed_slice());
    }
}

/// `let rec f x = .. and g y = ..`: the node of the definition ends behind `g`, the function `f`
/// in front of `and`, so `g` stands beside `f`.
fn part_bindings(text: &str, root: Node, parsed: &mut Parsed) {
    let mut firsts: FastMap<usize, usize> = FastMap::default();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        if node.kind() == "value_definition" {
            let mut bindings = children
                .iter()
                .filter(|child| child.kind() == "let_binding");
            if let (Some(first), Some(_)) = (bindings.next(), bindings.next()) {
                firsts.insert(node.start_byte(), first.end_byte());
            }
        }
        pending.extend(children);
    }
    if firsts.is_empty() {
        return;
    }
    let mut shortened: FastSet<u32> = FastSet::default();
    for (at, span) in parsed.spans.iter_mut().enumerate() {
        if let Some(&end) = firsts.get(&span.0)
            && end < span.1
        {
            let gone = text
                .get(end..span.1)
                .map_or(0, |rest| rest.matches('\n').count());
            span.1 = end;
            let symbol = &mut parsed.facts.symbols[at];
            symbol.end_line = symbol.end_line.saturating_sub(gone as u32).max(symbol.line);
            shortened.insert(at as u32);
        }
    }
    for at in 0..parsed.facts.symbols.len() {
        while let Some(parent) = parsed.facts.symbols[at].parent
            && shortened.contains(&parent)
            && parsed.spans[at].0 >= parsed.spans[parent as usize].1
        {
            parsed.facts.symbols[at].parent = parsed.facts.symbols[parent as usize].parent;
        }
    }
}

/// Adds the uses that no grammar query captures, `{ run = go }` and `[ go ]`, and gives each one
/// the module path in front of it.
fn add_uses(text: &str, uses: &[Use], parsed: &mut Parsed) {
    let known: FastSet<u32> = parsed
        .facts
        .refs
        .iter()
        .filter(|reference| matches!(reference.kind, RefKind::Call | RefKind::Value))
        .map(|reference| reference.byte)
        .collect();
    let mut line_starts = vec![0usize];
    line_starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    let mut added = false;
    for used in uses {
        let standard = used.reference.ends_with("|!|") && super::lang::ocaml::builtin(&used.name);
        if known.contains(&used.byte) || used.reference.starts_with("0>0|!") || standard {
            continue;
        }
        let byte = used.byte as usize;
        let scope = parsed
            .spans
            .iter()
            .enumerate()
            .filter(|(_, span)| (span.0..span.1).contains(&byte))
            .min_by_key(|(_, span)| span.1 - span.0)
            .map(|(at, _)| at as u32);
        added = true;
        parsed.facts.refs.push(Ref {
            kind: if used.called {
                RefKind::Call
            } else {
                RefKind::Value
            },
            name: used.name.as_str().into(),
            qualifier: (!used.path.is_empty()).then(|| used.path.as_str().into()),
            scope,
            line: line_starts.partition_point(|&start| start <= byte) as u32,
            byte: used.byte,
            arity: NO_ARITY,
        });
    }
    if added {
        parsed.facts.refs.sort_by(|a, b| {
            (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
                b.line,
                &b.name,
                b.kind,
                &b.qualifier,
                b.scope,
                b.byte,
            ))
        });
    }
}

struct Use {
    byte: u32,
    name: String,
    path: String,
    called: bool,
    reference: String,
}

struct Walk<'t> {
    text: &'t str,
    /// Definitions by the byte they start at and their name.
    places: FastMap<(usize, &'t str), u32>,
    /// Further definitions by line and name.
    named: FastMap<(u32, &'t str), u32>,
    bound: Vec<Bound>,
    /// The current environment; 0 has no `open`.
    environment: u32,
    environments: u32,
    lines: Vec<String>,
    uses: Vec<Use>,
}

/// Operators that every file has. They count only if the file or an opened module defines them.
const STANDARD: [&str; 38] = [
    "+", "-", "*", "/", "=", "<", ">", "<=", ">=", "<>", "==", "!=", "&&", "||", "@", "^", "|>",
    "@@", "::", ":=", "<-", ",", "+.", "-.", "*.", "/.", "**", "~-", "~-.", "!", "mod", "land",
    "lor", "lxor", "lsl", "lsr", "asr", "or",
];

impl<'t> Walk<'t> {
    fn of(&self, node: Node) -> &'t str {
        self.text.get(node.byte_range()).unwrap_or_default()
    }

    fn enter<R>(&mut self, walk: impl FnOnce(&mut Self) -> R) -> R {
        let (depth, environment) = (self.bound.len(), self.environment);
        let result = walk(self);
        self.bound.truncate(depth);
        self.environment = environment;
        result
    }

    /// The items of a file or `struct .. end`, which belong to the module `owner`.
    fn items(&mut self, node: Node, owner: Option<u32>) {
        let mut cursor = node.walk();
        let items: Vec<Node> = node.named_children(&mut cursor).collect();
        for item in items {
            self.item(item, Some(owner));
        }
    }

    /// One definition; `owner` is missing for one inside an expression.
    fn item(&mut self, item: Node, owner: Option<Option<u32>>) {
        let shown = |owner: Option<u32>| owner.map_or("-".to_owned(), |at| format!("#{at}"));
        match item.kind() {
            "value_definition" => self.values(item, owner),
            // `val load : string -> t` of an interface.
            "external" | "value_specification" => {
                if let Some(name) = child(item, "value_name") {
                    self.define(item, name, owner);
                }
            }
            "open_module" => {
                let Some(module) = item.child_by_field_name("module") else {
                    return;
                };
                let reference = self.module(module, shown(owner.flatten()).as_str());
                self.open(&reference);
            }
            "include_module" => {
                let Some(module) = item.child_by_field_name("module") else {
                    return;
                };
                let reference = self.module(module, shown(owner.flatten()).as_str());
                if let Some(owner) = owner {
                    self.lines.push(format!("I\t{}\t{reference}", shown(owner)));
                }
                self.open(&reference);
            }
            "module_definition" => {
                let mut cursor = item.walk();
                let bindings: Vec<Node> = item
                    .named_children(&mut cursor)
                    .filter(|child| child.kind() == "module_binding")
                    .collect();
                for binding in bindings {
                    self.module_binding(item, binding, owner);
                }
            }
            "class_definition" | "class_binding" => {
                self.enter(|walk| {
                    let mut cursor = item.walk();
                    let parts: Vec<Node> = item.named_children(&mut cursor).collect();
                    for part in parts {
                        if part.kind() == "parameter" {
                            walk.parameter(part);
                        } else {
                            walk.expression(part);
                        }
                    }
                });
            }
            _ => self.expression(item),
        }
    }

    fn open(&mut self, reference: &str) {
        let environment = self.environments;
        self.environments += 1;
        self.lines.push(format!(
            "E\t{environment}\t{}\t{reference}",
            self.environment
        ));
        self.environment = environment;
        self.bound.push(Bound::Open(environment));
    }

    fn define(&mut self, item: Node, name: Node, owner: Option<Option<u32>>) {
        let text = self.operator_text(name);
        let place = [item.start_byte(), name.start_byte()]
            .into_iter()
            .chain(name.parent().map(|parent| parent.start_byte()))
            .find_map(|start| {
                self.places
                    .get(&(start, text))
                    .or_else(|| self.places.get(&(start, self.of(name))))
                    .copied()
            })
            .or_else(|| {
                let line = item.start_position().row as u32 + 1;
                self.named.get(&(line, text)).copied()
            });
        match (owner, place) {
            (Some(owner), Some(place)) => {
                let shown = owner.map_or("-".to_owned(), |at| format!("#{at}"));
                self.lines.push(format!("V\t{shown}\t{text}\t{place}"));
                self.bound.push(Bound::Symbol(text.to_owned(), place));
            }
            (Some(_), None) => self.bound.push(Bound::Unknown(text.to_owned())),
            (None, _) => self.bound.push(Bound::Local(text.to_owned())),
        }
    }

    /// `>>=` of `( >>= )`.
    fn operator_text(&self, name: Node) -> &'t str {
        self.of(name)
            .trim_start_matches('(')
            .trim_end_matches(')')
            .trim()
    }

    /// `let rec f x = .. and g y = ..`
    fn values(&mut self, item: Node, owner: Option<Option<u32>>) {
        let mut cursor = item.walk();
        let children: Vec<Node> = item.children(&mut cursor).collect();
        let recursive = children.iter().any(|child| child.kind() == "rec");
        // `let* x = load ()` calls the operator.
        for operator in children
            .iter()
            .filter(|child| matches!(child.kind(), "let_operator" | "let_and_operator"))
        {
            self.value(*operator, None, true);
        }
        let bindings: Vec<Node> = children
            .iter()
            .copied()
            .filter(|child| child.kind() == "let_binding")
            .collect();
        let bind = |walk: &mut Self| {
            for binding in &bindings {
                let Some(pattern) = binding.child_by_field_name("pattern") else {
                    continue;
                };
                for name in walk.names(pattern) {
                    walk.define(item, name, owner);
                }
            }
        };
        if recursive {
            bind(self);
        }
        for binding in &bindings {
            self.enter(|walk| {
                let mut cursor = binding.walk();
                let parts: Vec<Node> = binding.named_children(&mut cursor).collect();
                let pattern = binding.child_by_field_name("pattern");
                for part in parts {
                    if part.kind() == "parameter" {
                        walk.parameter(part);
                    } else if Some(part) != pattern {
                        walk.expression(part);
                    }
                }
            });
        }
        if !recursive {
            bind(self);
        }
    }

    fn module_binding(&mut self, item: Node, binding: Node, owner: Option<Option<u32>>) {
        let Some(name) = child(binding, "module_name") else {
            return;
        };
        let text = self.of(name);
        let place = [item.start_byte(), binding.start_byte(), name.start_byte()]
            .iter()
            .find_map(|start| self.places.get(&(*start, text)).copied());
        let body = binding.child_by_field_name("body");
        let shown = owner
            .flatten()
            .map_or("-".to_owned(), |at| format!("#{at}"));
        // The modules of an interface have a signature.
        let signature = binding
            .child_by_field_name("module_type")
            .filter(|part| body.is_none() && part.kind() == "signature");
        let structure = body.and_then(structure_of).or(signature);
        let bound = match (structure, place) {
            (Some(structure), Some(place)) => {
                self.enter(|walk| {
                    let mut cursor = binding.walk();
                    let parameters: Vec<Node> = binding
                        .named_children(&mut cursor)
                        .filter(|part| part.kind() == "module_parameter")
                        .collect();
                    for parameter in parameters {
                        if let Some(name) = child(parameter, "module_name") {
                            walk.bound.push(Bound::Unknown(walk.of(name).to_owned()));
                        }
                    }
                    walk.items(structure, Some(place));
                });
                if owner.is_some() {
                    self.lines.push(format!("M\t{shown}\t{text}\t{place}"));
                }
                Bound::Module(text.to_owned(), place)
            }
            _ => {
                let reference = body.map(|body| self.module(body, &shown));
                match reference {
                    Some(reference) if !reference.ends_with("|!|") => {
                        if owner.is_some() {
                            self.lines.push(format!("A\t{shown}\t{text}\t{reference}"));
                        }
                        Bound::Alias(text.to_owned(), reference)
                    }
                    _ => Bound::Unknown(text.to_owned()),
                }
            }
        };
        self.bound.push(bound);
    }

    /// The reference of a module expression: `Fmt`, `Make (Int)`, `(M : S)`; the body of
    /// `struct .. end` is walked for the module around it.
    fn module(&mut self, node: Node, owner: &str) -> String {
        match node.kind() {
            "module_path" => self.module_path(node),
            "module_application" => {
                let mut cursor = node.walk();
                let parts: Vec<Node> = node.named_children(&mut cursor).collect();
                let functor = node.child_by_field_name("functor");
                for part in parts.iter().filter(|part| Some(**part) != functor) {
                    self.module(*part, "!");
                }
                functor.map_or_else(unknown, |functor| self.module(functor, "!"))
            }
            "parenthesized_module_expression" | "typed_module_expression" => {
                let mut cursor = node.walk();
                let inner = node.named_children(&mut cursor).find(|part| {
                    matches!(
                        part.kind(),
                        "module_path"
                            | "module_application"
                            | "structure"
                            | "typed_module_expression"
                            | "parenthesized_module_expression"
                    )
                });
                inner.map_or_else(unknown, |inner| self.module(inner, owner))
            }
            "structure" => {
                // `include struct let x = 1 end` defines for the module around it.
                let owner = match owner {
                    "-" => Some(None),
                    "!" => None,
                    _ => owner[1..].parse().ok().map(Some),
                };
                match owner {
                    Some(owner) => self.enter(|walk| walk.items(node, owner)),
                    None => self.enter(|walk| {
                        let mut cursor = node.walk();
                        let items: Vec<Node> = node.named_children(&mut cursor).collect();
                        for item in items {
                            walk.item(item, None);
                        }
                    }),
                }
                unknown()
            }
            _ => {
                self.expression(node);
                unknown()
            }
        }
    }

    /// `from>to|base|Path` of a path of modules.
    fn module_path(&self, node: Node) -> String {
        let path = self.of(node).replace([' ', '\n', '\t'], "");
        let (head, _) = path.split_once('.').unwrap_or((&path, ""));
        let rest = &path[head.len()..];
        for bound in self.bound.iter().rev() {
            match bound {
                Bound::Module(name, place) if name == head => {
                    return format!(
                        "{}|#{place}|{path}",
                        self.opens(|other| matches!(other, Bound::Module(name, _) if name == head))
                    );
                }
                Bound::Alias(name, target) if name == head => {
                    return format!("{target}{rest}");
                }
                Bound::Unknown(name) if name == head => return unknown(),
                _ => {}
            }
        }
        format!("{}|/|{path}", self.opens(|_| false))
    }

    /// The opens that stand behind the binding that `stops` finds, as `from>to`.
    fn opens(&self, stops: impl Fn(&Bound) -> bool) -> String {
        let mut end = 0;
        for bound in self.bound.iter().rev() {
            if stops(bound) {
                // The nearest open in front of the binding.
                let at = self
                    .bound
                    .iter()
                    .rposition(|other| std::ptr::eq(other, bound))
                    .unwrap_or(0);
                end = self.bound[..at]
                    .iter()
                    .rev()
                    .find_map(|bound| match bound {
                        Bound::Open(environment) => Some(*environment),
                        _ => None,
                    })
                    .unwrap_or(0);
                break;
            }
        }
        format!("{}>{end}", self.environment)
    }

    /// Notes the use of the value `name`, behind a module path if it has one.
    fn value(&mut self, name: Node, module: Option<Node>, called: bool) {
        let text = self.operator_text(name);
        if text.is_empty() {
            return;
        }
        let reference = match module {
            Some(module) => {
                let reference = self.module_path(module);
                if reference.ends_with("|!|") {
                    return;
                }
                reference
            }
            None => {
                let mut found = None;
                for bound in self.bound.iter().rev() {
                    match bound {
                        Bound::Local(other) | Bound::Unknown(other) if other == text => {
                            found = Some("!".to_owned());
                        }
                        Bound::Symbol(other, place) if other == text => {
                            found = Some(format!("#{place}"));
                        }
                        _ => continue,
                    }
                    let opens = self.opens(|other| std::ptr::eq(other, bound));
                    found = found.map(|base| format!("{opens}|{base}|"));
                    break;
                }
                let reference = found.unwrap_or_else(|| format!("{}|!|", self.opens(|_| false)));
                let (range, base) = reference.split_once('|').unwrap_or_default();
                let empty = range.split_once('>').is_some_and(|(from, to)| from == to);
                let reference = if empty {
                    format!("0>0|{base}")
                } else {
                    reference.clone()
                };
                if STANDARD.contains(&text) && !reference.contains('#') {
                    return;
                }
                reference
            }
        };
        self.uses.push(Use {
            byte: name.start_byte() as u32,
            name: text.to_owned(),
            path: module.map_or_else(String::new, |module| self.of(module).to_owned()),
            called,
            reference,
        });
    }

    /// The names that a pattern binds.
    fn names<'n>(&self, pattern: Node<'n>) -> Vec<Node<'n>> {
        let mut found = Vec::new();
        let mut pending = vec![pattern];
        while let Some(node) = pending.pop() {
            match node.kind() {
                "value_pattern" | "value_name" | "parenthesized_operator" => found.push(node),
                // `{ name; size = n }`
                "field_pattern" => {
                    let mut cursor = node.walk();
                    match node.child_by_field_name("pattern") {
                        Some(pattern) => pending.push(pattern),
                        None => {
                            let path = node
                                .named_children(&mut cursor)
                                .find(|child| child.kind() == "field_path");
                            found.extend(path.and_then(|path| child(path, "field_name")));
                        }
                    }
                }
                "constructor_path" | "type_constructor_path" | "module_path" => {}
                _ => {
                    let mut cursor = node.walk();
                    pending.extend(node.named_children(&mut cursor));
                }
            }
        }
        found
    }

    fn bind_locals(&mut self, pattern: Node) {
        for name in self.names(pattern) {
            let text = self.operator_text(name).to_owned();
            self.bound.push(Bound::Local(text));
        }
        // `(module M : S)`
        let mut pending = vec![pattern];
        while let Some(node) = pending.pop() {
            if node.kind() == "package_pattern" {
                if let Some(name) = child(node, "module_name") {
                    self.bound.push(Bound::Unknown(self.of(name).to_owned()));
                }
                continue;
            }
            let mut cursor = node.walk();
            pending.extend(node.named_children(&mut cursor));
        }
    }

    /// `x`, `~label`, `?(limit = 10)`
    fn parameter(&mut self, node: Node) {
        if let Some(default) = node.child_by_field_name("default") {
            self.expression(default);
        }
        if let Some(pattern) = node.child_by_field_name("pattern") {
            self.bind_locals(pattern);
        } else if let Some(label) = child(node, "label_name") {
            let text = self.of(label).to_owned();
            self.bound.push(Bound::Local(text));
        }
    }

    fn expression(&mut self, node: Node) {
        match node.kind() {
            "value_path" => {
                let Some(name) =
                    child(node, "value_name").or_else(|| child(node, "parenthesized_operator"))
                else {
                    return;
                };
                let called = is_called(node);
                self.value(name, child(node, "module_path"), called);
            }
            "let_expression" => self.enter(|walk| {
                let body = node.child_by_field_name("body");
                let mut cursor = node.walk();
                let parts: Vec<Node> = node.named_children(&mut cursor).collect();
                for part in parts {
                    if Some(part) == body {
                        walk.expression(part);
                    } else {
                        walk.item(part, None);
                    }
                }
            }),
            "local_open_expression" => self.enter(|walk| {
                let module = child(node, "module_path");
                if let Some(module) = module {
                    let reference = walk.module_path(module);
                    walk.open(&reference);
                }
                let mut cursor = node.walk();
                let parts: Vec<Node> = node.named_children(&mut cursor).collect();
                for part in parts {
                    if Some(part) != module {
                        walk.expression(part);
                    }
                }
            }),
            "fun_expression" => self.enter(|walk| {
                let mut cursor = node.walk();
                let parts: Vec<Node> = node.named_children(&mut cursor).collect();
                for part in parts {
                    if part.kind() == "parameter" {
                        walk.parameter(part);
                    } else {
                        walk.expression(part);
                    }
                }
            }),
            "match_case" => self.enter(|walk| {
                let pattern = node.child_by_field_name("pattern");
                if let Some(pattern) = pattern {
                    walk.bind_locals(pattern);
                }
                let mut cursor = node.walk();
                let parts: Vec<Node> = node.named_children(&mut cursor).collect();
                for part in parts {
                    if Some(part) != pattern {
                        walk.expression(part);
                    }
                }
            }),
            "for_expression" => self.enter(|walk| {
                for part in ["from", "to"] {
                    if let Some(part) = node.child_by_field_name(part) {
                        walk.expression(part);
                    }
                }
                if let Some(name) = node.child_by_field_name("name") {
                    walk.bind_locals(name);
                }
                if let Some(body) = child(node, "do_clause") {
                    walk.expression(body);
                }
            }),
            "object_expression" => self.enter(|walk| {
                let mut cursor = node.walk();
                let parts: Vec<Node> = node.named_children(&mut cursor).collect();
                for part in parts {
                    if part.kind().ends_with("_pattern") {
                        walk.bind_locals(part);
                    } else if part.kind() == "instance_variable_definition" {
                        walk.children(part);
                        if let Some(name) = child(part, "instance_variable_name") {
                            let text = walk.of(name).to_owned();
                            walk.bound.push(Bound::Local(text));
                        }
                    } else {
                        walk.enter(|walk| walk.children(part));
                    }
                }
            }),
            // `f ~limit` passes the value `limit`.
            "labeled_argument" => {
                let mut cursor = node.walk();
                let label = child(node, "label_name");
                let value = node
                    .named_children(&mut cursor)
                    .find(|part| Some(*part) != label);
                match (value, label) {
                    (Some(value), _) => self.expression(value),
                    (None, Some(label)) => self.value(label, None, false),
                    _ => {}
                }
            }
            // `{ limit }` as well.
            "field_expression" => match node.child_by_field_name("body") {
                Some(body) => self.expression(body),
                None => {
                    let name = child(node, "field_path").and_then(|path| child(path, "field_name"));
                    if let Some(name) = name {
                        self.value(name, None, false);
                    }
                }
            },
            "infix_expression" | "prefix_expression" => {
                if let Some(operator) = node.child_by_field_name("operator") {
                    self.value(operator, None, true);
                }
                self.children(node);
            }
            "module_definition" | "open_module" | "value_definition" => self.item(node, None),
            kind if kind.ends_with("_type")
                || kind.contains("type_constructor")
                || matches!(
                    kind,
                    "type_definition" | "comment" | "module_type_definition"
                ) => {}
            _ => self.children(node),
        }
    }

    fn children(&mut self, node: Node) {
        let mut cursor = node.walk();
        let parts: Vec<Node> = node.named_children(&mut cursor).collect();
        for part in parts {
            self.expression(part);
        }
    }
}

fn unknown() -> String {
    "0>0|!|".to_owned()
}

fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == kind)
}

/// `struct .. end` behind type constraints and brackets.
fn structure_of(body: Node<'_>) -> Option<Node<'_>> {
    let mut node = body;
    loop {
        match node.kind() {
            "structure" => return Some(node),
            "parenthesized_module_expression" | "typed_module_expression" => {
                let mut cursor = node.walk();
                node = node.named_children(&mut cursor).find(|part| {
                    matches!(
                        part.kind(),
                        "structure" | "typed_module_expression" | "parenthesized_module_expression"
                    )
                })?;
            }
            _ => return None,
        }
    }
}

/// Whether the value is applied: `f x`, `x |> f`, `f @@ x`.
fn is_called(node: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        "application_expression" => parent.child_by_field_name("function") == Some(node),
        "infix_expression" => {
            let operator = parent
                .child_by_field_name("operator")
                .map(|operator| operator.byte_range());
            let length = operator.map_or(0, |range| range.len());
            // `|>` and `@@` tell themselves apart by the side of the function.
            length == 2
                && (parent.child_by_field_name("right") == Some(node)
                    && parent
                        .child_by_field_name("operator")
                        .is_some_and(|operator| operator.kind() == "rel_operator")
                    || parent.child_by_field_name("left") == Some(node)
                        && parent
                            .child_by_field_name("operator")
                            .is_some_and(|operator| operator.kind() == "concat_operator"))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "open Import\nmodule A = Foo.Bar\nmodule F (X : S) = struct\n  include X\n  let rec f ?(a = 1) ~b { c; d = e } = f a b c e\nend\nmodule M = F (Int)\nlet ( >>= ) x f = f x\nlet a, b = 1, 2 and g = M.f\nlet h = function Some a -> A.(a >>= g) | None -> let open! List in b\nlet () = go ~b { b }\n";

    fn read(source: &str) -> Option<Vec<String>> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_ocaml::LANGUAGE_OCAML.into())
            .ok()?;
        let tree = parser.parse(source, None)?;
        let mut walk = Walk {
            text: source,
            places: FastMap::default(),
            named: FastMap::default(),
            bound: Vec::new(),
            environment: 0,
            environments: 1,
            lines: Vec::new(),
            uses: Vec::new(),
        };
        walk.items(tree.root_node(), None);
        Some(
            walk.lines
                .into_iter()
                .chain(
                    walk.uses
                        .into_iter()
                        .map(|used| format!("{} {}", used.name, used.reference)),
                )
                .collect(),
        )
    }

    #[test]
    fn opens_and_locals_are_told_apart() {
        let found = read(SOURCE).unwrap_or_default();
        for expected in [
            "E\t1\t0\t0>0|/|Import",
            "A\t-\tA\t1>0|/|Foo.Bar",
            "f 0>0|!|",
            "e 0>0|!|",
            "a 0>0|!|",
        ] {
            assert!(
                found.iter().any(|line| line == expected),
                "{expected} in {found:#?}"
            );
        }
    }

    #[test]
    fn cut_and_changed_sources_end() {
        for (at, _) in SOURCE.char_indices() {
            for changed in [
                SOURCE[..at].to_owned(),
                SOURCE[at..].to_owned(),
                format!("{} struct ( {}", &SOURCE[..at], &SOURCE[at..]),
                format!("{} let rec {}", &SOURCE[..at], &SOURCE[at..]),
            ] {
                assert!(read(&changed).is_some(), "{changed}");
            }
        }
    }
}
