//! Calls that no longer fit a changed signature: the number and the names of the arguments against
//! the parameters of the current declaration. The current source of both sides is read, so a
//! repaired caller drops out. What a spread, an overload or a decorator hides stays unsaid.

use super::{EdgeKind, FileType, Index, Node, Writer};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tree_sitter::Node as Syntax;

/// Files with callers read per answer; every one is parsed as a whole.
const FILES: usize = 64;

struct Parameter {
    name: String,
    required: bool,
    /// Python after `*`: by name only.
    named_only: bool,
}

/// What a call of the declaration may pass.
struct Contract {
    parameters: Vec<Parameter>,
    /// `*args`, `...rest`: any number by position.
    open: bool,
    /// `**kwargs`: any name.
    any_name: bool,
    /// The first parameter is the receiver: written only where the type is called.
    receiver: bool,
}

struct Passed {
    positions: usize,
    names: Vec<String>,
}

/// Per caller the first call that does not fit one of `changed`, with its line and callee.
pub(super) fn misfits(
    index: &Index,
    writer: &mut Writer,
    changed: &[u32],
) -> HashMap<u32, (u32, String)> {
    let mut found: HashMap<u32, (u32, String)> = HashMap::new();
    // Caller files with the sites to check: line, byte, caller, contract.
    let mut sites: BTreeMap<&str, Vec<(u32, u32, u32, usize)>> = BTreeMap::new();
    let mut contracts = Vec::new();
    // An inferred caller counts while nothing else has the name it calls.
    let shared: BTreeSet<&str> = {
        let mut seen = BTreeSet::new();
        let names = index
            .derived
            .symbols_iter()
            .filter(|symbol| symbol.kind().is_callable())
            .map(|symbol| index.string(symbol.name));
        if changed.is_empty() {
            BTreeSet::new()
        } else {
            names.filter(|name| !seen.insert(*name)).collect()
        }
    };
    for &node in changed {
        let unique = matches!(index.node(node), Node::Symbol(symbol) if !shared.contains(index.string(symbol.name)));
        let Some(contract) = contract(index, writer, node) else {
            continue;
        };
        contracts.push((node, contract));
        for edge in index.derived.incoming(node) {
            if !matches!(edge.kind(), EdgeKind::Calls | EdgeKind::Tests)
                || !(edge.is_exact() || unique)
            {
                continue;
            }
            let path = index.path_of(edge.node);
            if sites.len() == FILES && !sites.contains_key(path) {
                continue;
            }
            let list = sites.entry(path).or_default();
            index
                .derived
                .visit_occurrences(edge.node, node, edge, |site| {
                    list.push((site.line, site.byte, edge.node, contracts.len() - 1));
                });
        }
    }
    for (path, mut list) in sites {
        let Some(language) = list
            .first()
            .and_then(|site| index.file_of(site.2).file_type())
        else {
            continue;
        };
        let Some(source) = writer.source(path) else {
            continue;
        };
        let Some(tree) = super::super::local::parse(path, source, language) else {
            continue;
        };
        list.sort_unstable();
        for (line, byte, caller, at) in list {
            let (node, contract) = &contracts[at];
            let Node::Symbol(symbol) = index.node(*node) else {
                continue;
            };
            let name = index.string(symbol.name);
            let start = byte as usize;
            if source.get(start..start + name.len()) != Some(name) {
                continue;
            }
            let misfit = tree
                .root_node()
                .named_descendant_for_byte_range(start, start + name.len())
                .and_then(|callee| passed(callee, source, language))
                .and_then(|passed| contract.misfit(&passed));
            if let Some(misfit) = misfit {
                found
                    .entry(caller)
                    .or_insert_with(|| (line, format!("{name} {misfit}")));
            }
        }
    }
    found
}

fn named(node: Syntax<'_>) -> Vec<Syntax<'_>> {
    node.named_children(&mut node.walk())
        .filter(|child| !child.is_extra())
        .collect()
}

/// The parameters at the declaration. `None` where the text does not settle them.
fn contract(index: &Index, writer: &mut Writer, node: u32) -> Option<Contract> {
    let Node::Symbol(symbol) = index.node(node) else {
        return None;
    };
    let name = index.string(symbol.name);
    let file = index.file_of(node);
    // Overloads: another declaration of the name can take the call.
    let alone = (file.first_symbol..file.first_symbol + file.symbol_count)
        .filter_map(|other| index.derived.symbol_at(other as usize))
        .filter(|other| other.parent == symbol.parent && index.string(other.name) == name)
        .count()
        == 1;
    let language = file.file_type()?;
    let path = index.path_of(node);
    let source = writer.source(path)?;
    if !alone {
        return None;
    }
    let tree = super::super::local::parse(path, source, language)?;
    let row = symbol.line as usize - 1;
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.start_position().row > row || node.end_position().row < row {
            continue;
        }
        let own = node
            .child_by_field_name("name")
            .is_some_and(|id| id.start_position().row == row && &source[id.byte_range()] == name);
        if own {
            // `const greet = (name) => ...` declares the function in its value.
            let value = node.child_by_field_name("value").unwrap_or(node);
            let list = value
                .child_by_field_name("parameters")
                .or_else(|| node.child_by_field_name("parameters"));
            if let Some(list) = list {
                return (!node.has_error())
                    .then(|| read(node, list, source, language))
                    .flatten();
            }
        }
        stack.extend(named(node));
    }
    None
}

fn read(
    declaration: Syntax<'_>,
    list: Syntax<'_>,
    source: &str,
    language: FileType,
) -> Option<Contract> {
    let text = |node: Syntax<'_>| source[node.byte_range()].to_owned();
    let mut contract = Contract {
        parameters: Vec::new(),
        open: false,
        any_name: false,
        receiver: false,
    };
    let mut named_only = false;
    let mut is_static = false;
    if language == FileType::Python
        && let Some(parent) = declaration.parent()
        && parent.kind() == "decorated_definition"
    {
        for decorator in named(parent) {
            if decorator.kind() == "decorator" {
                match source[decorator.byte_range()]
                    .trim_start_matches('@')
                    .trim()
                {
                    "staticmethod" => is_static = true,
                    "classmethod" | "abstractmethod" | "abc.abstractmethod" | "override" => {}
                    // It can change what a call may pass.
                    _ => return None,
                }
            }
        }
    }
    for child in named(list) {
        let mut push = |name: String, required: bool| {
            contract.parameters.push(Parameter {
                name,
                required,
                named_only,
            });
        };
        let label = |field: &str| child.child_by_field_name(field).map(text);
        match (language, child.kind()) {
            (FileType::Go, "parameter_declaration") => {
                let names: Vec<_> = child
                    .children_by_field_name("name", &mut child.walk())
                    .map(text)
                    .collect();
                if names.is_empty() {
                    push(String::new(), true);
                }
                for name in names {
                    push(name, true);
                }
            }
            (FileType::Go, "variadic_parameter_declaration") => contract.open = true,
            (FileType::Python, "identifier") => push(text(child), true),
            (FileType::Python, "typed_parameter") => {
                let first = child.named_child(0)?;
                match first.kind() {
                    "list_splat_pattern" => {
                        contract.open = true;
                        named_only = true;
                    }
                    "dictionary_splat_pattern" => contract.any_name = true,
                    _ => push(text(first), true),
                }
            }
            (FileType::Python, "default_parameter" | "typed_default_parameter") => {
                push(label("name")?, false);
            }
            (FileType::Python, "list_splat_pattern") => {
                contract.open = true;
                named_only = true;
            }
            (FileType::Python, "keyword_separator") => named_only = true,
            (FileType::Python, "positional_separator") => {}
            (FileType::Python, "dictionary_splat_pattern") => contract.any_name = true,
            (
                FileType::TypeScript | FileType::JavaScript,
                "required_parameter" | "optional_parameter",
            ) => {
                let pattern = child.child_by_field_name("pattern")?;
                match pattern.kind() {
                    "this" => {}
                    "rest_pattern" => contract.open = true,
                    _ => push(
                        text(pattern),
                        child.kind() == "required_parameter"
                            && child.child_by_field_name("value").is_none(),
                    ),
                }
            }
            (FileType::JavaScript, "rest_pattern") => contract.open = true,
            (FileType::JavaScript, "assignment_pattern") => push(text(child), false),
            (FileType::JavaScript, "identifier" | "object_pattern" | "array_pattern") => {
                push(text(child), true);
            }
            (FileType::Java, "formal_parameter") => push(label("name")?, true),
            (FileType::Java, "spread_parameter") => contract.open = true,
            (FileType::Java, "receiver_parameter") => {}
            (FileType::Rust, "self_parameter") => contract.receiver = true,
            (FileType::Rust, "parameter") => push(label("pattern")?, true),
            (FileType::Rust, "attribute_item") => return None,
            _ => return None,
        }
    }
    if language == FileType::Python && !is_static {
        let mut above = declaration.parent();
        while let Some(node) = above {
            match node.kind() {
                "class_definition" => {
                    contract.receiver = true;
                    if contract.parameters.is_empty() {
                        return None;
                    }
                    contract.parameters.remove(0);
                    break;
                }
                "function_definition" => break,
                _ => above = node.parent(),
            }
        }
    }
    Some(contract)
}

/// The arguments of the call whose callee ends at this name.
fn passed(name: Syntax<'_>, source: &str, language: FileType) -> Option<Passed> {
    let mut callee = name;
    let call = loop {
        let parent = callee.parent()?;
        match parent.kind() {
            "call_expression" | "call" | "method_invocation" => {
                let written = ["function", "name"]
                    .iter()
                    .any(|field| parent.child_by_field_name(field) == Some(callee));
                break written.then_some(parent)?;
            }
            // `store.Save`, `Self::save`, `save::<T>`: the name ends the callee.
            "selector_expression"
            | "attribute"
            | "member_expression"
            | "field_expression"
            | "scoped_identifier"
            | "generic_function"
            | "non_null_expression" => {
                if parent.end_byte() != callee.end_byte() && parent.kind() != "generic_function" {
                    return None;
                }
                callee = parent;
            }
            _ => return None,
        }
    };
    let mut passed = Passed {
        positions: 0,
        names: Vec::new(),
    };
    let arguments = named(call.child_by_field_name("arguments")?);
    for argument in &arguments {
        match argument.kind() {
            // `f(xs...)`, `f(*args, **options)`, `f(...rest)`.
            "variadic_argument" | "list_splat" | "dictionary_splat" | "spread_element" => {
                return None;
            }
            "keyword_argument" => {
                let name = argument.child_by_field_name("name")?;
                passed.names.push(source[name.byte_range()].to_owned());
            }
            "generator_expression" | "attribute_item" => return None,
            _ => passed.positions += 1,
        }
    }
    // Go hands every result of `f(g())` over, and Rust takes the receiver of `T::f(x, 1)` first.
    let several = language == FileType::Go
        && matches!(arguments[..], [only] if only.kind() == "call_expression");
    (!several && !call.has_error()).then_some(passed)
}

impl Contract {
    fn misfit(&self, passed: &Passed) -> Option<String> {
        let complaint = self.complaint(passed.positions, &passed.names)?;
        // Called on the type, the receiver is the first argument.
        if self.receiver && passed.positions > 0 {
            self.complaint(passed.positions - 1, &passed.names)?;
        }
        Some(complaint)
    }

    fn complaint(&self, positions: usize, names: &[String]) -> Option<String> {
        let by_position: Vec<&Parameter> =
            self.parameters.iter().filter(|p| !p.named_only).collect();
        if let Some(name) = names
            .iter()
            .find(|name| !self.any_name && self.parameters.iter().all(|p| p.name != **name))
        {
            return Some(format!("passes {name}=, takes {}", self.list()));
        }
        let missing = self
            .parameters
            .iter()
            .enumerate()
            .find(|(at, parameter)| {
                parameter.required
                    && (parameter.named_only || *at >= positions)
                    && !names.contains(&parameter.name)
            })
            .map(|(_, parameter)| parameter.name.as_str());
        let total = positions + names.len();
        if positions > by_position.len() && !self.open {
            return Some(format!("passes {total}, takes {}", self.list()));
        }
        missing.map(|_| format!("passes {total}, takes {}", self.list()))
    }

    /// `(id, email, force?)`
    fn list(&self) -> String {
        let mut names: Vec<String> = self
            .parameters
            .iter()
            .map(|parameter| {
                let name = if parameter.name.is_empty() {
                    "_"
                } else {
                    parameter.name.as_str()
                };
                format!("{name}{}", if parameter.required { "" } else { "?" })
            })
            .collect();
        if self.open {
            names.push("...".to_owned());
        }
        format!("({})", names.join(", "))
    }
}
