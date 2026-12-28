//! Declarations of a Solidity file that decide which function a call runs, and per call what is
//! called with which arguments. An expression is written down as text; the resolver knows the
//! types of other files and gives each part its type (`crate::resolve::solidity`).

use super::engine::Parsed;
use super::fast::tree::Tree;
use super::found_refs::{self, Found};
use crate::domain::facts::{RefKind, SourceIdentity, SourceIdentityKind};
use std::cell::Cell;
use std::ops::Range;
use tree_sitter::Node;

/// A node of the grammar or of the reader (`fast::solidity`); both name kinds and fields alike.
pub(super) trait Syntax: Copy {
    fn kind(&self) -> &str;
    fn is_named(&self) -> bool;
    fn byte_range(&self) -> Range<usize>;
    /// The line on which it starts, from 1.
    fn line(&self) -> usize;
    fn parent(&self) -> Option<Self>;
    fn child_by_field_name(&self, field: &str) -> Option<Self>;
    /// The children with their fields, or nothing for a child without one.
    fn children(&self) -> Vec<(Self, &str)>;
}

impl Syntax for Node<'_> {
    fn kind(&self) -> &str {
        Node::kind(self)
    }

    fn is_named(&self) -> bool {
        Node::is_named(self)
    }

    fn byte_range(&self) -> Range<usize> {
        Node::byte_range(self)
    }

    fn line(&self) -> usize {
        self.start_position().row + 1
    }

    fn parent(&self) -> Option<Self> {
        Node::parent(self)
    }

    fn child_by_field_name(&self, field: &str) -> Option<Self> {
        Node::child_by_field_name(self, field)
    }

    fn children(&self) -> Vec<(Self, &str)> {
        let mut children = Vec::with_capacity(self.child_count() as usize);
        let mut cursor = self.walk();
        let mut more = cursor.goto_first_child();
        while more {
            children.push((cursor.node(), cursor.field_name().unwrap_or_default()));
            more = cursor.goto_next_sibling();
        }
        children
    }
}

impl Syntax for (&Tree<'_>, usize) {
    fn kind(&self) -> &str {
        self.0.kind(self.1)
    }

    fn is_named(&self) -> bool {
        self.0.nodes[self.1].named
    }

    fn byte_range(&self) -> Range<usize> {
        let node = &self.0.nodes[self.1];
        node.start as usize..node.end as usize
    }

    fn line(&self) -> usize {
        self.0.nodes[self.1].line as usize
    }

    fn parent(&self) -> Option<Self> {
        let (tree, node) = *self;
        tree.parent(node).map(|parent| (tree, parent))
    }

    fn child_by_field_name(&self, field: &str) -> Option<Self> {
        let (tree, node) = *self;
        tree.child(node, field).map(|child| (tree, child))
    }

    fn children(&self) -> Vec<(Self, &str)> {
        let (tree, node) = *self;
        tree.kids(node)
            .iter()
            .map(|&child| ((tree, child as usize), tree.nodes[child as usize].field))
            .collect()
    }
}

/// Longer expressions hold data; their type stays open.
const EXPRESSION_BYTES: usize = 600;
/// Generated sources nest thousands of expressions: the type of one that is nested deeper stays
/// open, and uses are read down to this many nodes.
const EXPRESSION_DEPTH: usize = 24;
const NODE_DEPTH: usize = 150;

/// The pass over the tree of the grammar.
pub(super) fn post_parse(source: &[u8], root: Node, parsed: &mut Parsed, _: bool) {
    if let Ok(text) = std::str::from_utf8(source) {
        add(text, root, parsed);
    }
}

/// Adds two file-level identities. `SolidityDeclarations`, seen by other files: `I path name=there,..`
/// (`X=*` for the whole file, `*` for every name), `C name line parent;..`, `S owner name line`
/// and `F owner.name field type`, `E owner name line value:line;..`, `T owner name line type`,
/// `V owner name line type visibility`, `M owner name line kind type name;.. type;.. body
/// visibility` and
/// `U owner what target global`.
/// `CallArguments`: `byte contract mode callee argument..` per use, separated by tabs.
///
/// Expressions: a name, `:type` of a variable or cast, `#..` for a literal, `?` for what is not
/// known, and `(op part ..)` with the operators `.`, `[`, `:`, `c` (call), `new`, `type`, `+`, `-`,
/// `?`, `a` (list) and `t` (tuple).
pub(super) fn add(text: &str, root: impl Syntax, parsed: &mut Parsed) {
    let mut walk = Walk {
        text,
        lines: Vec::new(),
        uses: Vec::new(),
        found: Vec::new(),
        contract: String::new(),
        locals: Vec::new(),
        depth: 0,
        encoding: Cell::new(0),
    };
    walk.items(root);
    let (lines, uses, found) = (walk.lines, walk.uses, walk.found);
    found_refs::add(text, found, parsed);
    let facts = &mut parsed.facts;
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    for (kind, lines) in [
        (SourceIdentityKind::SolidityDeclarations, lines),
        (SourceIdentityKind::CallArguments, uses),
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

struct Walk<'t> {
    text: &'t str,
    lines: Vec<String>,
    uses: Vec<String>,
    found: Vec<Found>,
    contract: String,
    /// Variables with their type, the innermost last.
    locals: Vec<(String, String)>,
    /// Statements and expressions around the current one.
    depth: usize,
    encoding: Cell<usize>,
}

fn named<S: Syntax>(node: S) -> Vec<S> {
    node.children()
        .into_iter()
        .map(|(child, _)| child)
        .filter(|child| child.is_named() && child.kind() != "comment")
        .collect()
}

fn of_kind<S: Syntax>(node: S, kind: &str) -> Vec<S> {
    named(node)
        .into_iter()
        .filter(|child| child.kind() == kind)
        .collect()
}

/// The expression behind wrappers and brackets.
fn inner<S: Syntax>(node: S) -> S {
    let mut node = node;
    while matches!(node.kind(), "expression" | "parenthesized_expression") {
        match named(node).first() {
            Some(child) => node = *child,
            None => break,
        }
    }
    node
}

/// The parts of a chain: `rows[1].load(2).id`.
fn is_chain(node: impl Syntax) -> bool {
    matches!(
        node.kind(),
        "member_expression"
            | "array_access"
            | "slice_access"
            | "call_expression"
            | "struct_expression"
    )
}

/// The start of a chain and the operators in front of it, the outer one first. The grammar reads
/// `a || row.load(1)` as a call of `a || row.load`.
fn start<S: Syntax>(node: S) -> (Vec<S>, S) {
    let mut operators = Vec::new();
    let mut node = node;
    loop {
        let next = match node.kind() {
            "expression" => named(node).into_iter().next(),
            "binary_expression" | "assignment_expression" | "augmented_assignment_expression" => {
                node.child_by_field_name("right")
            }
            "unary_expression" => node.child_by_field_name("argument"),
            "ternary_expression" => named(node).pop(),
            _ => None,
        };
        let Some(next) = next else {
            return (operators, node);
        };
        if node.kind() != "expression" {
            operators.push(node);
        }
        node = next;
    }
}

/// `uint` is short for `uint256`.
fn canonical(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join("_");
    match name.as_str() {
        "uint" => "uint256".to_owned(),
        "int" => "int256".to_owned(),
        "byte" => "bytes1".to_owned(),
        _ => name,
    }
}

impl<'t> Walk<'t> {
    fn of(&self, node: impl Syntax) -> &'t str {
        self.text.get(node.byte_range()).unwrap_or_default()
    }

    /// The text of a name or path without the blanks that may stand in it.
    fn path(&self, node: impl Syntax) -> String {
        self.of(node).split_whitespace().collect()
    }

    fn field(&self, node: impl Syntax, field: &str) -> String {
        node.child_by_field_name(field)
            .map_or_else(String::new, |child| self.path(child))
    }

    fn items(&mut self, node: impl Syntax) {
        for item in named(node) {
            self.item(item);
        }
    }

    fn item(&mut self, item: impl Syntax) {
        let owner = self.contract.clone();
        let line = item.child_by_field_name("name").unwrap_or(item).line();
        match item.kind() {
            "import_directive" => self.import(item),
            "contract_declaration" | "interface_declaration" | "library_declaration" => {
                let name = self.field(item, "name");
                let parents: Vec<String> = of_kind(item, "inheritance_specifier")
                    .into_iter()
                    .filter_map(|parent| parent.child_by_field_name("ancestor"))
                    .map(|parent| self.path(parent))
                    .collect();
                self.lines
                    .push(format!("C\t{name}\t{line}\t{}", parents.join(";")));
                self.contract = name;
                for parent in of_kind(item, "inheritance_specifier") {
                    self.children(parent);
                }
                if let Some(body) = item.child_by_field_name("body") {
                    self.items(body);
                }
                self.contract = owner;
            }
            "struct_declaration" => {
                let name = self.field(item, "name");
                self.lines.push(format!("S\t{owner}\t{name}\t{line}"));
                for member in item
                    .child_by_field_name("body")
                    .map(|body| of_kind(body, "struct_member"))
                    .unwrap_or_default()
                {
                    let type_name = self.type_of(member);
                    let field = self.field(member, "name");
                    self.lines
                        .push(format!("F\t{owner}.{name}\t{field}\t{type_name}"));
                }
            }
            "enum_declaration" => {
                let name = self.field(item, "name");
                let values: Vec<String> = item
                    .child_by_field_name("body")
                    .map(|body| of_kind(body, "enum_value"))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|value| format!("{}:{}", self.of(value), value.line()))
                    .collect();
                self.lines
                    .push(format!("E\t{owner}\t{name}\t{line}\t{}", values.join(";")));
            }
            "user_defined_type_definition" => {
                let name = self.field(item, "name");
                let type_name = of_kind(item, "primitive_type")
                    .first()
                    .map_or_else(String::new, |node| canonical(self.of(*node)));
                self.lines
                    .push(format!("T\t{owner}\t{name}\t{line}\t{type_name}"));
            }
            "constant_variable_declaration" | "state_variable_declaration" => {
                let name = self.field(item, "name");
                let type_name = self.type_of(item);
                let visibility = self.visibility(item, "internal");
                self.lines.push(format!(
                    "V\t{owner}\t{name}\t{line}\t{type_name}\t{visibility}"
                ));
                if let Some(value) = item.child_by_field_name("value") {
                    self.expression(value);
                }
            }
            "using_directive" => self.using(item, &owner),
            "function_definition"
            | "modifier_definition"
            | "constructor_definition"
            | "fallback_receive_definition"
            | "event_definition"
            | "error_declaration" => self.routine(item, &owner, line),
            _ => {}
        }
    }

    /// `import {Row as Line} from "./Row.sol";`
    fn import(&mut self, item: impl Syntax) {
        let Some(source) = item.child_by_field_name("source") else {
            return;
        };
        let path = self.of(source).trim_matches(['"', '\'']).to_owned();
        let mut names: Vec<(String, String)> = Vec::new();
        let mut whole = false;
        for (part, field) in item.children() {
            let text = self.of(part).to_owned();
            match field {
                "import_name" => names.push((text.clone(), text)),
                "alias" => match names.last_mut() {
                    Some(last) if !whole => last.0 = text,
                    _ => names.push((text, "*".to_owned())),
                },
                _ => whole |= text == "*",
            }
        }
        let names: Vec<String> = names
            .into_iter()
            .map(|(here, there)| format!("{here}={there}"))
            .collect();
        let names = if names.is_empty() {
            "*".to_owned()
        } else {
            names.join(",")
        };
        self.lines.push(format!("I\t{path}\t{names}"));
    }

    /// `using {plus as +, minus} for Amount global;`
    fn using(&mut self, item: impl Syntax, owner: &str) {
        let what = match of_kind(item, "type_alias").first() {
            Some(library) => self.path(*library),
            None => {
                let functions: Vec<_> = of_kind(item, "using_alias")
                    .into_iter()
                    .filter_map(|alias| named(alias).into_iter().next())
                    .collect();
                for function in &functions {
                    self.note(*function, "v", &[]);
                }
                let functions: Vec<String> =
                    functions.iter().map(|name| self.path(*name)).collect();
                format!("{{{}", functions.join(","))
            }
        };
        let target = item.child_by_field_name("source").map(|source| {
            if source.kind() == "any_source_type" {
                "*".to_owned()
            } else {
                self.type_text(source)
            }
        });
        let global = item
            .children()
            .iter()
            .any(|(child, _)| child.kind() == "global");
        self.lines.push(format!(
            "U\t{owner}\t{what}\t{}\t{}",
            target.unwrap_or_default(),
            if global { "global" } else { "" }
        ));
    }

    fn visibility(&self, item: impl Syntax, default: &'static str) -> &'t str {
        of_kind(item, "visibility")
            .first()
            .map_or(default, |visibility| self.of(*visibility))
    }

    fn routine(&mut self, item: impl Syntax, owner: &str, line: usize) {
        let kind = match item.kind() {
            "function_definition" => "function",
            "modifier_definition" => "modifier",
            "event_definition" => "event",
            "error_declaration" => "error",
            _ => "constructor",
        };
        let depth = self.locals.len();
        let mut parameters = Vec::new();
        for parameter in named(item).into_iter().filter(|part| {
            matches!(
                part.kind(),
                "parameter" | "event_parameter" | "error_parameter"
            )
        }) {
            let (type_name, name) = self.declared(parameter);
            parameters.push(format!("{type_name} {name}"));
        }
        let results: Vec<String> = item
            .child_by_field_name("return_type")
            .map(|results| of_kind(results, "parameter"))
            .unwrap_or_default()
            .into_iter()
            .map(|result| self.declared(result).0)
            .collect();
        let body = if item.child_by_field_name("body").is_some() {
            "body"
        } else {
            ""
        };
        // Nobody calls a constructor or `receive` by name.
        if kind != "constructor" {
            self.lines.push(format!(
                "M\t{owner}\t{}\t{line}\t{kind}\t{}\t{}\t{body}\t{}",
                self.field(item, "name"),
                parameters.join(";"),
                results.join(";"),
                self.visibility(item, "public"),
            ));
        }
        for part in named(item) {
            match part.kind() {
                "modifier_invocation" => self.modifier(part),
                "function_body" => self.statement(part),
                _ => {}
            }
        }
        self.locals.truncate(depth);
    }

    /// The type and name of a parameter, which is a variable from here on.
    fn declared(&mut self, node: impl Syntax) -> (String, String) {
        let type_name = self.type_of(node);
        let name = self.field(node, "name");
        if !name.is_empty() {
            self.locals.push((name.clone(), type_name.clone()));
        }
        (type_name, name)
    }

    fn type_of(&self, node: impl Syntax) -> String {
        node.child_by_field_name("type")
            .map_or_else(|| "?".to_owned(), |type_name| self.type_text(type_name))
    }

    /// A type without blanks: `uint256`, `Lib.Row`, `address_payable`, `Row[]`, `Row[3]`,
    /// `mapping<address=>Row>`, `function{address,Row}`.
    fn type_text(&self, node: impl Syntax) -> String {
        let depth = self.encoding.get();
        if depth >= EXPRESSION_DEPTH {
            return "?".to_owned();
        }
        self.encoding.set(depth + 1);
        let text = self.written_type(node);
        self.encoding.set(depth);
        text
    }

    fn written_type(&self, node: impl Syntax) -> String {
        match node.kind() {
            "primitive_type" => return canonical(self.of(node)),
            "user_defined_type" | "type_alias" => return self.path(node),
            _ => {}
        }
        if let (Some(key), Some(value)) = (
            node.child_by_field_name("key_type"),
            node.child_by_field_name("value_type"),
        ) {
            return format!(
                "mapping<{}=>{}>",
                self.type_text(key),
                self.type_text(value)
            );
        }
        let children = node.children();
        if children
            .first()
            .is_some_and(|(first, _)| first.kind() == "function")
        {
            let parameters: Vec<String> = of_kind(node, "parameter")
                .into_iter()
                .map(|parameter| self.type_of(parameter))
                .collect();
            return format!("function{{{}}}", parameters.join(","));
        }
        let parts = named(node);
        let Some(first) = parts.first() else {
            return "?".to_owned();
        };
        if children.len() > 1 && first.kind() == "type_name" {
            let size = parts.get(1).map_or("", |size| {
                let text = self.of(*size);
                if text.bytes().all(|byte| byte.is_ascii_digit()) {
                    text
                } else {
                    "_"
                }
            });
            return format!("{}[{size}]", self.type_text(*first));
        }
        self.type_text(*first)
    }

    fn children(&mut self, node: impl Syntax) {
        for child in named(node) {
            self.statement(child);
        }
    }

    fn statement(&mut self, node: impl Syntax) {
        self.deeper(|walk| walk.read_statement(node));
    }

    fn deeper(&mut self, read: impl FnOnce(&mut Self)) {
        if self.depth < NODE_DEPTH {
            self.depth += 1;
            read(self);
            self.depth -= 1;
        }
    }

    fn read_statement(&mut self, node: impl Syntax) {
        match node.kind() {
            "function_body" | "block_statement" | "for_statement" => {
                let depth = self.locals.len();
                self.children(node);
                self.locals.truncate(depth);
            }
            "variable_declaration_statement" => {
                if let Some(value) = node.child_by_field_name("value") {
                    self.expression(value);
                }
                let mut pending = vec![node];
                while let Some(part) = pending.pop() {
                    match part.kind() {
                        "variable_declaration" => {
                            self.declared(part);
                        }
                        "expression" => {}
                        _ => pending.extend(named(part)),
                    }
                }
            }
            "try_statement" => {
                if let Some(attempt) = node.child_by_field_name("attempt") {
                    self.expression(attempt);
                }
                let depth = self.locals.len();
                for part in named(node) {
                    match part.kind() {
                        "parameter" => {
                            self.declared(part);
                        }
                        "block_statement" => self.statement(part),
                        "catch_clause" => {
                            self.locals.truncate(depth);
                            for part in named(part) {
                                if part.kind() == "parameter" {
                                    self.declared(part);
                                } else {
                                    self.statement(part);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                self.locals.truncate(depth);
            }
            "emit_statement" => self.raised(node, "name"),
            "revert_statement" => self.raised(node, "error"),
            // Yul has names of its own.
            "assembly_statement" | "comment" => {}
            "expression" => self.expression(node),
            _ => self.children(node),
        }
    }

    /// `emit Library.Done(1)` and `revert Library.Failed(1)`
    fn raised(&mut self, node: impl Syntax, field: &str) {
        let name = node.child_by_field_name(field);
        let arguments: Vec<_> = named(node)
            .into_iter()
            .flat_map(|part| {
                if part.kind() == "revert_arguments" {
                    of_kind(part, "call_argument")
                } else {
                    vec![part]
                }
            })
            .filter(|part| part.kind() == "call_argument")
            .collect();
        if let Some(name) = name {
            let named = named(name).into_iter().next().unwrap_or(name);
            match named.kind() {
                // `revert Failed(1)` may be one expression.
                "call_expression" => self.call(named, "e"),
                "identifier" | "member_expression" | "user_defined_type" => {
                    self.note(named, "e", &arguments);
                    self.within(named);
                }
                // `revert(string(load(1)))`
                _ => self.expression(name),
            }
        }
        for argument in arguments {
            self.children(argument);
        }
    }

    /// `onlyOwner(row)`, `Base(1)` of a constructor, `Library.guard`
    fn modifier(&mut self, node: impl Syntax) {
        let names = of_kind(node, "identifier");
        let arguments = of_kind(node, "call_argument");
        let Some((last, front)) = names.split_last() else {
            return;
        };
        let mut callee = String::new();
        for name in front {
            callee = member(&callee, self.of(*name));
        }
        callee = member(&callee, self.of(*last));
        self.add(*last, "m", &callee, &arguments);
        for argument in arguments {
            self.children(argument);
        }
    }

    /// The uses inside an expression.
    fn expression(&mut self, node: impl Syntax) {
        self.deeper(|walk| walk.read_expression(node));
    }

    fn read_expression(&mut self, node: impl Syntax) {
        let mut node = inner(node);
        // `a + b + c` nests on the left: a sum of thousands of parts is no depth.
        while node.kind() == "binary_expression" {
            if let Some(right) = node.child_by_field_name("right") {
                self.statement(right);
            }
            match node.child_by_field_name("left") {
                Some(left) => node = inner(left),
                None => return,
            }
        }
        match node.kind() {
            "call_expression" => self.call(node, "f"),
            "new_expression" => {
                let type_name = node.child_by_field_name("name");
                let created = type_name
                    .and_then(|name| named(name).into_iter().next())
                    .filter(|name| name.kind() == "user_defined_type")
                    .and_then(|path| of_kind(path, "identifier").pop());
                if let (Some(name), Some(type_name)) = (created, type_name) {
                    let callee = self.type_text(type_name);
                    self.add(name, "n", &callee, &[]);
                }
                for argument in of_kind(node, "call_argument") {
                    self.children(argument);
                }
            }
            "member_expression" => {
                self.member_value(node);
                self.within(node);
            }
            "assembly_statement" => {}
            _ => {
                for child in named(node) {
                    self.statement(child);
                }
            }
        }
    }

    /// The uses inside the object of `object.name`.
    fn within(&mut self, node: impl Syntax) {
        let Some(object) = node.child_by_field_name("object") else {
            return;
        };
        let first = inner(start(object).1);
        let name = self.of(first);
        // `SLOT.derive(1)` reads a constant.
        if first.kind() == "identifier"
            && self.variable(name).is_none()
            && !name.bytes().any(|byte| byte.is_ascii_lowercase())
        {
            self.note(first, "v", &[]);
        }
        if object.kind() != "identifier" {
            self.expression(object);
        }
    }

    /// `Library.load` and `this.load.selector` name a function without a call.
    fn member_value(&mut self, node: impl Syntax) {
        let Some(object) = node.child_by_field_name("object") else {
            return;
        };
        let object = inner(start(object).1);
        let above = {
            let mut parent = node.parent();
            while parent.is_some_and(|parent| parent.kind() == "expression") {
                parent = parent.and_then(|parent| parent.parent());
            }
            parent
        };
        let selected = above.is_some_and(|parent| {
            parent.kind() == "member_expression" && self.field(parent, "property") == "selector"
        });
        let text = self.of(object);
        // `Limits.MAX`, `Math.Rounding.Ceil`, `this.load`
        let telling = matches!(text, "this" | "super")
            || text.starts_with(char::is_uppercase)
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'));
        if selected || telling {
            self.note(node, "v", &[]);
        }
    }

    fn call(&mut self, node: impl Syntax, mode: &str) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        let arguments = of_kind(node, "call_argument");
        let mut callee = self.start_of(function);
        // `pay{value: 1}(row)`
        if callee.kind() == "struct_expression" {
            for option in of_kind(callee, "struct_field_assignment") {
                if let Some(value) = option.child_by_field_name("value") {
                    self.expression(value);
                }
            }
            if let Some(function) = callee.child_by_field_name("type") {
                callee = self.start_of(function);
            }
        }
        self.note(callee, mode, &arguments);
        // `verify(row, compare)` and `abi.encodeCall(token.send, (to, 1))` hand a function over.
        let encodes = self.path(callee) == "abi.encodeCall";
        for argument in &arguments {
            for value in named(*argument).into_iter().map(inner) {
                let name = self.of(value);
                let function = value.kind() == "identifier"
                    && !name.starts_with(char::is_uppercase)
                    && self.variable(name).is_none();
                if function || encodes && value.kind() == "member_expression" {
                    self.note(value, "v", &[]);
                }
            }
        }
        match callee.kind() {
            "identifier" | "user_defined_type" => {}
            "member_expression" => self.within(callee),
            _ => self.expression(callee),
        }
        for argument in arguments {
            self.children(argument);
        }
    }

    /// The start of a chain; the uses in front of the operators before it are read.
    fn start_of<S: Syntax>(&mut self, node: S) -> S {
        let (operators, first) = start(node);
        for operator in operators {
            let operands: Vec<_> = named(operator)
                .into_iter()
                .filter(|part| part.kind() == "expression")
                .collect();
            for operand in operands.iter().rev().skip(1).rev() {
                self.expression(*operand);
            }
        }
        inner(first)
    }

    /// Notes the use of the function that a callee names.
    fn note<S: Syntax>(&mut self, callee: S, mode: &str, arguments: &[S]) {
        let name = match callee.kind() {
            "identifier" => Some(callee),
            "member_expression" => callee.child_by_field_name("property"),
            "user_defined_type" => of_kind(callee, "identifier").pop(),
            _ => None,
        };
        if let Some(name) = name {
            let text = if is_chain(callee) {
                self.chain(callee).0
            } else {
                self.encode(callee)
            };
            self.add(name, mode, &text, arguments);
        }
    }

    fn add<S: Syntax>(&mut self, name: S, mode: &str, callee: &str, arguments: &[S]) {
        let forms: Vec<String> = arguments
            .iter()
            .flat_map(|argument| {
                named(*argument).into_iter().map(|part| {
                    if part.kind() == "call_struct_argument" {
                        let value = part
                            .child_by_field_name("value")
                            .map_or_else(|| "?".to_owned(), |value| self.encode(value));
                        format!("{}={value}", self.field(part, "name"))
                    } else {
                        self.encode(part)
                    }
                })
            })
            .collect();
        let mut line = format!(
            "{}\t{}\t{mode}\t{callee}",
            name.byte_range().start,
            self.contract
        );
        for form in forms {
            line.push('\t');
            line.push_str(&form);
        }
        self.uses.push(line);
        self.found.push(Found {
            byte: name.byte_range().start as u32,
            name: self.of(name).to_owned(),
            qualifier: None,
            kind: if mode == "v" {
                RefKind::Value
            } else {
                RefKind::Call
            },
        });
    }

    fn variable(&self, name: &str) -> Option<&str> {
        self.locals
            .iter()
            .rev()
            .find(|(local, _)| local == name)
            .map(|(_, type_name)| type_name.as_str())
    }

    fn encode(&self, node: impl Syntax) -> String {
        if self.encoding.get() >= EXPRESSION_DEPTH {
            return "?".to_owned();
        }
        self.encoding.set(self.encoding.get() + 1);
        let text = self.encoded(node);
        self.encoding.set(self.encoding.get() - 1);
        if text.len() > EXPRESSION_BYTES {
            "?".to_owned()
        } else {
            text
        }
    }

    fn encoded(&self, node: impl Syntax) -> String {
        let node = inner(node);
        let field = |name: &str| {
            node.child_by_field_name(name)
                .map_or_else(|| "?".to_owned(), |part| self.encode(part))
        };
        if is_chain(node) {
            let (text, operators) = self.chain(node);
            return operators
                .into_iter()
                .rev()
                .fold(text, |text, operator| self.operated(operator, text));
        }
        match node.kind() {
            "identifier" => match self.variable(self.of(node)) {
                Some(type_name) => format!(":{type_name}"),
                None => self.of(node).to_owned(),
            },
            "user_defined_type" => {
                let mut path = String::new();
                for name in of_kind(node, "identifier") {
                    path = if path.is_empty() {
                        self.encode(name)
                    } else {
                        member(&path, self.of(name))
                    };
                }
                path
            }
            "type_cast_expression" => named(node).first().map_or_else(
                || "?".to_owned(),
                |type_name| format!(":{}", canonical(self.of(*type_name))),
            ),
            "payable_conversion_expression" => ":address_payable".to_owned(),
            "meta_type_expression" | "new_expression" => {
                let type_name = node
                    .child_by_field_name("name")
                    .or_else(|| named(node).first().copied())
                    .map_or_else(|| "?".to_owned(), |name| self.type_text(name));
                let operator = if node.kind() == "new_expression" {
                    "new"
                } else {
                    "type"
                };
                format!("({operator} {type_name})")
            }
            "primitive_type" => format!("={}", canonical(self.of(node))),
            "number_literal" => number(self.of(node)),
            "string_literal" | "unicode_string_literal" => {
                format!("#s{}", self.of(node).len().saturating_sub(2))
            }
            "hex_string_literal" => {
                format!("#s{}", self.of(node).len().saturating_sub(5) / 2)
            }
            "boolean_literal" => ":bool".to_owned(),
            "binary_expression"
            | "unary_expression"
            | "ternary_expression"
            | "assignment_expression"
            | "augmented_assignment_expression" => {
                let last = named(node)
                    .pop()
                    .map_or_else(|| "?".to_owned(), |part| self.encode(part));
                self.operated(node, last)
            }
            "update_expression" => field("argument"),
            "tuple_expression" => {
                let parts = named(node);
                match parts.as_slice() {
                    [only] => self.encode(*only),
                    parts => {
                        let parts: Vec<String> =
                            parts.iter().map(|part| self.encode(*part)).collect();
                        format!("(t {})", parts.join(" "))
                    }
                }
            }
            "inline_array_expression" => {
                let parts = named(node);
                let first = parts
                    .first()
                    .map_or_else(|| "?".to_owned(), |part| self.encode(*part));
                format!("(a {} {first})", parts.len())
            }
            _ => "?".to_owned(),
        }
    }

    /// The text of a chain, and the operators that the grammar put inside its start.
    fn chain<S: Syntax>(&self, node: S) -> (String, Vec<S>) {
        let before = ["object", "base", "function", "type"]
            .iter()
            .find_map(|field| node.child_by_field_name(field));
        let depth = self.encoding.get();
        let Some(before) = before.filter(|_| depth < EXPRESSION_DEPTH) else {
            return ("?".to_owned(), Vec::new());
        };
        self.encoding.set(depth + 1);
        let (mut operators, first) = start(before);
        let (first, more) = if is_chain(first) {
            self.chain(first)
        } else {
            (self.encode(first), Vec::new())
        };
        operators.extend(more);
        let text = match node.kind() {
            "member_expression" => member(&first, &self.field(node, "property")),
            "array_access" if node.child_by_field_name("index").is_some() => format!("([ {first})"),
            "array_access" => format!("([] {first})"),
            "slice_access" => format!("(: {first})"),
            "call_expression" => {
                let mut text = format!("(c {first}");
                for argument in of_kind(node, "call_argument") {
                    for part in named(argument) {
                        text.push(' ');
                        if part.kind() == "call_struct_argument" {
                            text.push('?');
                        } else {
                            text.push_str(&self.encode(part));
                        }
                    }
                }
                text.push(')');
                text
            }
            _ => first,
        };
        self.encoding.set(depth);
        if text.len() > EXPRESSION_BYTES {
            return ("?".to_owned(), operators);
        }
        (text, operators)
    }

    /// The type of an operation whose last operand is written down as `last`.
    fn operated(&self, node: impl Syntax, last: String) -> String {
        let left = || {
            node.child_by_field_name("left")
                .map_or_else(|| "?".to_owned(), |part| self.encode(part))
        };
        match (node.kind(), self.field(node, "operator").as_str()) {
            ("binary_expression", "||" | "&&" | "==" | "!=" | "<" | ">" | "<=" | ">=")
            | ("unary_expression", "!") => ":bool".to_owned(),
            ("binary_expression", "<<" | ">>" | "**") => left(),
            ("binary_expression", _) => format!("(+ {} {last})", left()),
            ("unary_expression", "-") => format!("(- {last})"),
            ("ternary_expression", _) => {
                let one = named(node)
                    .get(1)
                    .map_or_else(|| "?".to_owned(), |part| self.encode(*part));
                format!("(? {one} {last})")
            }
            ("assignment_expression" | "augmented_assignment_expression", _) => left(),
            _ => last,
        }
    }
}

fn member(object: &str, name: &str) -> String {
    if object.is_empty() {
        name.to_owned()
    } else {
        format!("(. {object} {name})")
    }
}

/// `#0`, `#8` for a number of at most eight bits, `#x4.32` for a hexadecimal one of four bytes.
fn number(text: &str) -> String {
    let digits = text.split_whitespace().next().unwrap_or_default();
    let digits = digits.replace('_', "");
    if let Some(hexadecimal) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        let value = hexadecimal.trim_start_matches('0');
        let first = value.chars().next().and_then(|digit| digit.to_digit(16));
        let bits = match first {
            Some(first) => (value.len() - 1) * 4 + (32 - first.leading_zeros() as usize),
            None => 0,
        };
        return format!("#x{}.{bits}", hexadecimal.len() / 2);
    }
    let unit: u64 = match text.split_whitespace().nth(1) {
        Some("gwei") => 1_000_000_000,
        Some("szabo") => 1_000_000_000_000,
        Some("finney") => 1_000_000_000_000_000,
        Some("ether") => 1_000_000_000_000_000_000,
        Some("minutes") => 60,
        Some("hours") => 3600,
        Some("days") => 86_400,
        Some("weeks") => 604_800,
        Some("years") => 31_536_000,
        _ => 1,
    };
    let lower = digits.to_ascii_lowercase();
    let (mantissa, exponent) = lower.split_once('e').unwrap_or((&lower, "0"));
    let (whole, part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let Ok(exponent) = exponent.parse::<i64>() else {
        return "?".to_owned();
    };
    let zeros = exponent - part.len() as i64;
    if !(-40..=100).contains(&zeros) {
        return "?".to_owned();
    }
    // Limits such as 2^255 - 1 are written out, so the digits count exactly.
    let mut limbs: Vec<u64> = Vec::new();
    let mut times = |factor: u64, more: u64| {
        let mut carry = u128::from(more);
        for limb in &mut limbs {
            carry += u128::from(*limb) * u128::from(factor);
            *limb = carry as u64;
            carry >>= 64;
        }
        if carry > 0 {
            limbs.push(carry as u64);
        }
    };
    for digit in whole.bytes().chain(part.bytes()) {
        if !digit.is_ascii_digit() {
            return "?".to_owned();
        }
        times(10, u64::from(digit - b'0'));
    }
    for _ in 0..zeros {
        times(10, 0);
    }
    times(unit, 0);
    for _ in zeros..0 {
        let mut rest = 0;
        for limb in limbs.iter_mut().rev() {
            let value = rest << 64 | u128::from(*limb);
            *limb = (value / 10) as u64;
            rest = value % 10;
        }
    }
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
    let bits = limbs
        .last()
        .map_or(0, |last| limbs.len() * 64 - last.leading_zeros() as usize);
    format!("#{bits}")
}

#[cfg(test)]
mod tests {
    use super::number;

    #[test]
    fn numbers_have_exact_bits() {
        for (text, expected) in [
            ("0", "#0"),
            ("255", "#8"),
            ("256", "#9"),
            ("1_000", "#10"),
            ("1e18", "#60"),
            ("1.5e18", "#61"),
            ("0.5 ether", "#59"),
            ("2 days", "#18"),
            (
                "57896044618658097711785492504343953926634992332820282019728792003956564819967",
                "#255",
            ),
            (
                "57896044618658097711785492504343953926634992332820282019728792003956564819968",
                "#256",
            ),
            ("0xff", "#x1.8"),
            ("0x00ff", "#x2.8"),
            ("1e999", "?"),
        ] {
            assert_eq!(number(text), expected, "{text}");
        }
    }
}
