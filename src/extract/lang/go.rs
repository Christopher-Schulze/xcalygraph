//! Go: package-level visibility by capitalization, `_test.go` test functions, `main` entry.

use super::Pack;
use crate::domain::facts::{self, Binding, FLAG_ENTRY, FLAG_TEST, Import, Ref, RefKind, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::go_text;
use crate::domain::hash::{FastMap, FastSet as HashSet};
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion};
use crate::extract::fast::go::expression;
use std::borrow::Cow;
use tree_sitter::Node;

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Go,
    language: |_| tree_sitter_go::LANGUAGE.into(),
    query: include_str!("../queries/go.scm"),
    hooks: Hooks {
        exported,
        signature_prefix,
        flags,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin,
    },
};

/// One declared local: a parameter, a named result or a variable of a function body.
pub(in crate::extract) struct Local {
    /// Start of the name; selects the enclosing symbol.
    pub position: usize,
    /// End of the declaration (start for a parameter): its value reads the names before this
    /// byte, the local is visible behind it.
    pub value_byte: usize,
    /// End of the innermost block, clause or function literal; `None` for the whole symbol.
    pub end: Option<usize>,
    pub line: u32,
    pub name: String,
    pub type_name: String,
    pub declared: bool,
}

/// Name, start byte and line of a declared local.
pub(in crate::extract) type LocalName<'a> = (&'a str, usize, u32);

/// Locals of `names := values` and `var names = values` ending at `value_byte`.
pub(in crate::extract) fn declare_values(
    names: &[LocalName],
    values: &[&str],
    value_byte: usize,
    end: Option<usize>,
    locals: &mut Vec<Local>,
) {
    for (slot, &(name, position, line)) in names.iter().enumerate() {
        let (type_name, declared) = if names.len() == values.len() {
            go_text::binding_type(values[slot])
        } else if let [value] = values {
            let (value, declared) = go_text::binding_type(value);
            match value.strip_prefix(facts::TYPEOF_PREFIX) {
                _ if slot == 0 => (value, declared),
                Some(call) if call.ends_with(go_text::CALL) => {
                    (format!("{}{slot}:{call}", facts::GO_RESULT_PREFIX), false)
                }
                _ => (facts::PATTERN_BINDING.to_owned(), false),
            }
        } else {
            (facts::PATTERN_BINDING.to_owned(), false)
        };
        declare(
            (name, position, line),
            (type_name, declared),
            value_byte,
            end,
            locals,
        );
    }
}

/// Locals of `names := range value`.
pub(in crate::extract) fn declare_range(
    names: &[LocalName],
    value: &str,
    value_byte: usize,
    end: Option<usize>,
    locals: &mut Vec<Local>,
) {
    let value = go_text::value(value);
    for (slot, &name) in names.iter().enumerate() {
        // A single name takes the values of a channel or a one-value iterator, else an index.
        let (layer, prefix) = match (slot, names.len()) {
            (0, 1) => (go_text::CHANNEL, facts::GO_RANGE_FIRST_PREFIX),
            (1, _) => (go_text::ELEMENT, facts::GO_RANGE_PREFIX),
            _ => {
                let unknown = (facts::PATTERN_BINDING.to_owned(), false);
                declare(name, unknown, value_byte, end, locals);
                continue;
            }
        };
        let kind = match &value {
            Some(go_text::Value::Shape(shape)) => shape
                .strip_prefix(layer)
                .map(|element| (element.to_owned(), true)),
            Some(go_text::Value::Expression(value)) => Some((format!("{prefix}{value}"), false)),
            None => None,
        };
        declare(
            name,
            kind.unwrap_or_else(|| (facts::PATTERN_BINDING.to_owned(), false)),
            value_byte,
            end,
            locals,
        );
    }
}

/// Locals of `names T`: parameters, results and `var` declarations.
pub(in crate::extract) fn declare_typed(
    names: &[LocalName],
    type_text: &str,
    value_byte: usize,
    end: Option<usize>,
    locals: &mut Vec<Local>,
) {
    let shape = go_text::shape(type_text);
    for &name in names {
        declare(name, (shape.clone(), true), value_byte, end, locals);
    }
}

/// The type of a package variable whose signature cannot tell it: a table of anonymous structs.
pub(in crate::extract) fn declare_package(
    names: &[LocalName],
    type_text: Option<&str>,
    values: &[&str],
    value_byte: usize,
    locals: &mut Vec<Local>,
) {
    let shape = match (names, type_text, values) {
        ([_], Some(kind), _) => go_text::shape(kind),
        ([_], None, [value]) => go_text::binding_type(value).0,
        _ => return,
    };
    if shape.contains(go_text::ANONYMOUS) {
        locals.push(Local {
            position: names[0].1,
            value_byte,
            end: None,
            line: names[0].2,
            name: String::new(),
            type_name: shape,
            declared: true,
        });
    }
}

/// The variable of a type switch in one clause: the only listed type, else the switched value.
pub(in crate::extract) fn declare_case(
    name: LocalName,
    value: &str,
    types: &[&str],
    clause: (usize, usize),
    locals: &mut Vec<Local>,
) {
    let kind = match types {
        [single] if *single != "nil" => (go_text::shape(single), true),
        _ => go_text::binding_type(value),
    };
    declare(name, kind, clause.0, Some(clause.1), locals);
}

fn declare(
    (name, position, line): LocalName,
    (type_name, declared): (String, bool),
    value_byte: usize,
    end: Option<usize>,
    locals: &mut Vec<Local>,
) {
    if name == "_" {
        return;
    }
    locals.push(Local {
        position,
        value_byte,
        end,
        line,
        name: name.to_owned(),
        type_name: if type_name.is_empty() {
            facts::PATTERN_BINDING.to_owned()
        } else {
            type_name
        },
        declared,
    });
}

/// Bindings of the locals that a receiver, a bare name or another local reads.
pub(in crate::extract) fn bindings(
    locals: Vec<Local>,
    refs: &[Ref],
    scope_of: impl Fn(usize) -> Option<u32>,
) -> Vec<Binding> {
    let read: HashSet<String> = refs
        .iter()
        .filter(|reference| reference.kind != RefKind::Type)
        .filter_map(|reference| match reference.qualifier.as_deref() {
            Some(qualifier) => go_text::head(qualifier),
            None => Some(reference.name.as_str()),
        })
        .chain(locals.iter().filter_map(|local| {
            let (_, expression) = local.type_name.rsplit_once(':')?;
            go_text::head(expression)
        }))
        .map(str::to_owned)
        .collect();
    locals
        .into_iter()
        .filter(|local| local.name.is_empty() || read.contains(&local.name))
        .map(|local| Binding {
            scope: scope_of(local.position),
            name: local.name.into(),
            type_name: local.type_name.into(),
            line: local.line,
            visibility: local.end.map(|end| local.value_byte as u32 + 1..end as u32),
            value_byte: local.value_byte as u32,
            declared: local.declared,
        })
        .collect()
}

/// Where a local hides the package declaration of its name.
pub(in crate::extract) struct Shadows<'a> {
    extents: FastMap<&'a str, Vec<Extent>>,
}

/// Scope, first and last byte.
type Extent = (Option<u32>, usize, usize);

impl<'a> Shadows<'a> {
    pub fn new(locals: &'a [Local], scope_of: impl Fn(usize) -> Option<u32>) -> Self {
        let mut extents: FastMap<&str, Vec<_>> = FastMap::default();
        for local in locals {
            extents.entry(local.name.as_str()).or_default().push((
                scope_of(local.position),
                local.value_byte,
                local.end.unwrap_or(usize::MAX),
            ));
        }
        Self { extents }
    }

    /// Whether the bare `name` at `byte` in `scope` is a local.
    pub fn hide(&self, name: &str, byte: usize, scope: Option<u32>) -> bool {
        self.extents.get(name).is_some_and(|extents| {
            extents
                .iter()
                .any(|&(owner, from, end)| owner == scope && from <= byte && byte < end)
        })
    }
}

/// An identifier that starts an operand of an expression: `Limit`, `cfg` in `cfg.Limit`.
pub(in crate::extract) struct Read {
    pub start: usize,
    pub end: usize,
    pub line: u32,
    /// Start, end and line of the name selected from it.
    pub member: Option<(usize, usize, u32)>,
    /// Arity of a call behind brackets, with the first name in them: `One[Row](x)`. A local
    /// name there is an index and the callee an element of the value.
    pub call: Option<(u8, Option<(usize, usize)>)>,
}

/// Value references of the names no other rule records: package constants, variables and
/// functions, and exported names of imported packages. `taken` holds the recorded name starts.
pub(in crate::extract) fn read_refs(
    reads: Vec<Read>,
    source: &str,
    imports: &[Import],
    shadows: &Shadows,
    taken: &HashSet<usize>,
    scope_of: impl Fn(usize) -> Option<u32>,
) -> Vec<Ref> {
    let mut refs = Vec::new();
    let packages: HashSet<Cow<str>> = imports
        .iter()
        .flat_map(|import| match import.alias.as_deref() {
            Some(alias) => vec![alias.into()],
            None => package_names(&import.spec),
        })
        .collect();
    for read in reads {
        let head = &source[read.start..read.end];
        if head == "_" || builtin(head) {
            continue;
        }
        let scope = scope_of(read.start);
        if shadows.hide(head, read.start, scope) {
            continue;
        }
        let imported = packages.contains(head);
        let (start, end, line, qualifier) = match read.member {
            Some((start, end, line)) if imported => (start, end, line, Some(head.into())),
            None if imported => continue,
            _ => (read.start, read.end, read.line, None),
        };
        if taken.contains(&start) {
            continue;
        }
        let called = read.call.filter(|(_, argument)| {
            // The brackets behind `value.field` belong to the field.
            (imported || read.member.is_none())
                && !argument.is_some_and(|(from, to)| shadows.hide(&source[from..to], from, scope))
        });
        refs.push(Ref {
            kind: if called.is_some() {
                RefKind::Call
            } else {
                RefKind::Value
            },
            name: source[start..end].into(),
            qualifier,
            scope,
            line,
            byte: start as u32,
            arity: called.map_or(facts::NO_ARITY, |(arity, _)| arity),
        });
    }
    refs
}

/// The names that an import path may introduce: `yaml` of `gopkg.in/yaml.v3` or `go-yaml`,
/// `gocheck` of `go-check`. Go allows no package item of the name an import introduces.
fn package_names(path: &str) -> Vec<Cow<'_, str>> {
    let mut names: Vec<Cow<str>> = path.split(['/', '.', '-']).map(Cow::from).collect();
    if let Some(last) = path.rsplit('/').next()
        && last.contains(['-', '.'])
    {
        names.push(last.replace(['-', '.'], "").into());
    }
    names
}

/// Every operand identifier of a syntax tree. Names of declarations, parameters, range and
/// `:=` targets are locals or symbols; a key of a struct literal is a field.
///
/// The second list holds the references of every expression with brackets, by its byte range.
pub(in crate::extract) fn reads(root: Node, source: &str) -> (Vec<Read>, Vec<Bracketed>) {
    let mut found = Vec::new();
    let mut bracketed = Vec::new();
    // Node, its parent, and whether a key of the literal around it names a field.
    let mut open = vec![(root, root, false)];
    while let Some((node, parent, fields)) = open.pop() {
        // Which names are locals is unknown in code the grammar could not read.
        if node.is_error() {
            continue;
        }
        if has_brackets(node)
            && let line = node.start_position().row as u32 + 1
            && let Some((refs, reads)) = expression(source, node.byte_range(), line)
        {
            found.extend(reads);
            bracketed.push((node.byte_range(), refs));
            continue;
        }
        // `grid[at.Row][at.Column]` reads like a type with arguments: `at` is an operand there,
        // or the package of a real type.
        if !matches!(node.kind(), "identifier" | "package_identifier") {
            let declared = match node.kind() {
                "range_clause" | "short_var_declaration" => Some("left"),
                "receive_statement" if defines(node) => Some("left"),
                "type_switch_statement" => Some("alias"),
                "var_spec" | "const_spec" => Some("name"),
                "keyed_element" if fields => Some("key"),
                _ => None,
            };
            let fields = match node.kind() {
                "composite_literal" => !node.child_by_field_name("type").is_some_and(|kind| {
                    matches!(
                        kind.kind(),
                        "map_type" | "slice_type" | "array_type" | "implicit_length_array_type"
                    )
                }),
                "literal_value" => fields,
                _ => true,
            };
            let mut cursor = node.walk();
            let mut more = cursor.goto_first_child();
            while more {
                let child = cursor.node();
                let field = declared.and_then(|_| cursor.field_name());
                let names_field = field == Some("key")
                    && child
                        .named_child(0)
                        .is_some_and(|key| key.kind() == "identifier");
                let skipped = declared.is_some()
                    && field == declared
                    && (field != Some("key") || names_field);
                if child.is_named() && !skipped {
                    open.push((child, node, fields));
                }
                more = cursor.goto_next_sibling();
            }
            continue;
        }
        let member = match parent.kind() {
            "package_clause"
            | "import_spec"
            | "function_declaration"
            | "parameter_declaration"
            | "variadic_parameter_declaration"
            | "type_parameter_declaration" => continue,
            "selector_expression" => parent.child_by_field_name("field").map(|field| {
                let line = field.start_position().row as u32 + 1;
                (field.start_byte(), field.end_byte(), line)
            }),
            _ => None,
        };
        found.push(Read {
            start: node.start_byte(),
            end: node.end_byte(),
            line: node.start_position().row as u32 + 1,
            member,
            call: None,
        });
    }
    bracketed.sort_unstable_by_key(|(range, _)| range.start);
    (found, bracketed)
}

/// Byte range of an expression and the references in it.
pub(in crate::extract) type Bracketed = (std::ops::Range<usize>, Vec<Ref>);

/// Whether an expression reads a name with brackets behind it, or calls it.
fn has_brackets(node: Node) -> bool {
    let kind_of = |field: &str| node.child_by_field_name(field).map(|child| child.kind());
    match node.kind() {
        "index_expression" | "type_instantiation_expression" => true,
        "call_expression" => {
            kind_of("type_arguments").is_some() || kind_of("function") == Some("index_expression")
        }
        "type_conversion_expression" => {
            matches!(kind_of("type"), Some("generic_type" | "parenthesized_type"))
        }
        _ => false,
    }
}

fn defines(node: Node) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| child.kind() == ":=")
}

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// Every local of a file, with the lexical extent Go gives it.
pub(in crate::extract) fn locals(root: Node, source: &[u8]) -> Vec<Local> {
    let text = |node: Node| node.utf8_text(source).unwrap_or_default();
    let mut locals = Vec::new();
    let mut open: Vec<(Node, Option<usize>)> = vec![(root, None)];
    while let Some((node, end)) = open.pop() {
        let names = |field: &str| -> Vec<Node> {
            let mut cursor = node.walk();
            node.children_by_field_name(field, &mut cursor)
                .flat_map(|child| {
                    if child.kind() == "expression_list" {
                        named(child)
                    } else {
                        vec![child]
                    }
                })
                .filter(|child| child.is_named() && !child.is_extra())
                .collect()
        };
        let local_names = |field: &str| -> Vec<LocalName> {
            names(field)
                .into_iter()
                .map(|name| {
                    let line = name.start_position().row as u32 + 1;
                    (text(name), name.start_byte(), line)
                })
                .collect()
        };
        let mut inner = end;
        match node.kind() {
            "function_declaration" | "method_declaration" | "func_literal" => {
                let end = (node.kind() == "func_literal").then(|| node.end_byte());
                for field in ["receiver", "parameters", "result"] {
                    let Some(list) = node
                        .child_by_field_name(field)
                        .filter(|list| list.kind() == "parameter_list")
                    else {
                        continue;
                    };
                    for parameter in named(list) {
                        let Some(kind) = parameter.child_by_field_name("type") else {
                            continue;
                        };
                        let mut cursor = parameter.walk();
                        let names: Vec<LocalName> = parameter
                            .children_by_field_name("name", &mut cursor)
                            .filter(Node::is_named)
                            .map(|name| {
                                let line = name.start_position().row as u32 + 1;
                                (text(name), name.start_byte(), line)
                            })
                            .collect();
                        let written = if parameter.kind() == "variadic_parameter_declaration" {
                            format!("...{}", text(kind))
                        } else {
                            text(kind).to_owned()
                        };
                        declare_typed(&names, &written, parameter.start_byte(), end, &mut locals);
                    }
                }
                if let Some(body) = node.child_by_field_name("body") {
                    open.extend(named(body).into_iter().map(|child| (child, end)));
                }
                continue;
            }
            "block" | "if_statement" => inner = Some(node.end_byte()),
            "for_statement" => {
                inner = Some(node.end_byte());
                if let Some(range) = named(node)
                    .into_iter()
                    .find(|child| child.kind() == "range_clause")
                    && defines(range)
                    && let Some(left) = range.child_by_field_name("left")
                    && let Some(right) = range.child_by_field_name("right")
                {
                    let names: Vec<LocalName> = named(left)
                        .into_iter()
                        .map(|name| {
                            let line = name.start_position().row as u32 + 1;
                            (text(name), name.start_byte(), line)
                        })
                        .collect();
                    declare_range(&names, text(right), right.end_byte(), inner, &mut locals);
                }
            }
            "expression_switch_statement" | "type_switch_statement" | "select_statement" => {
                let children = named(node);
                let close = node.end_byte().saturating_sub(1);
                let is_clause = |child: &Node| {
                    matches!(
                        child.kind(),
                        "expression_case" | "type_case" | "default_case" | "communication_case"
                    )
                };
                let alias = local_names("alias");
                for (index, &child) in children.iter().enumerate() {
                    if !is_clause(&child) {
                        open.push((child, Some(node.end_byte())));
                        continue;
                    }
                    let end = children[index + 1..]
                        .iter()
                        .find(|next| is_clause(next))
                        .map_or(close, Node::start_byte);
                    open.push((child, Some(end)));
                    if let (Some(&name), Some(value)) =
                        (alias.first(), node.child_by_field_name("value"))
                    {
                        let mut cursor = child.walk();
                        let types: Vec<&str> = child
                            .children_by_field_name("type", &mut cursor)
                            .filter(|kind| kind.is_named() && !kind.is_extra())
                            .map(text)
                            .collect();
                        let clause = (child.start_byte(), end);
                        declare_case(name, text(value), &types, clause, &mut locals);
                    }
                }
                continue;
            }
            "short_var_declaration" | "receive_statement" if defines(node) => {
                let values: Vec<&str> = names("right").into_iter().map(text).collect();
                let names = local_names("left");
                declare_values(&names, &values, node.end_byte(), end, &mut locals);
            }
            "var_spec" | "const_spec" => {
                let declared = local_names("name");
                if package_level(node) {
                    if node.kind() == "var_spec" {
                        let values: Vec<&str> = names("value").into_iter().map(text).collect();
                        let kind = node.child_by_field_name("type").map(text);
                        declare_package(&declared, kind, &values, node.end_byte(), &mut locals);
                    }
                } else if let Some(kind) = node.child_by_field_name("type") {
                    declare_typed(&declared, text(kind), node.end_byte(), end, &mut locals);
                } else {
                    let values: Vec<&str> = names("value").into_iter().map(text).collect();
                    declare_values(&declared, &values, node.end_byte(), end, &mut locals);
                }
            }
            _ => {}
        }
        open.extend(named(node).into_iter().map(|child| (child, inner)));
    }
    locals
}

/// Whether a `var` or `const` spec declares package values, which other files resolve by signature.
fn package_level(spec: Node) -> bool {
    let mut parent = spec.parent();
    while let Some(node) = parent
        && matches!(
            node.kind(),
            "var_spec_list" | "var_declaration" | "const_declaration"
        )
    {
        parent = node.parent();
    }
    parent.is_none_or(|node| node.kind() == "source_file")
}

/// Predeclared Go functions and types.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "append"
            | "cap"
            | "clear"
            | "close"
            | "complex"
            | "copy"
            | "delete"
            | "imag"
            | "len"
            | "make"
            | "max"
            | "min"
            | "new"
            | "panic"
            | "print"
            | "println"
            | "real"
            | "recover"
            | "bool"
            | "byte"
            | "complex64"
            | "complex128"
            | "error"
            | "float32"
            | "float64"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "rune"
            | "string"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "uintptr"
            | "any"
            | "comparable"
    )
}

fn exported(definition: &Definition) -> bool {
    definition.name.starts_with(|ch: char| ch.is_uppercase())
}

fn signature_prefix(kind: SymKind, text: &str) -> &'static str {
    match kind {
        SymKind::Struct | SymKind::Iface | SymKind::Alias if !text.starts_with("type") => "type ",
        SymKind::Const if !text.starts_with("const") => "const ",
        SymKind::Var if !text.starts_with("var") => "var ",
        _ => "",
    }
}

fn flags(definition: &Definition, context: &FileContext) -> u8 {
    let mut flags = 0;
    let test_prefix = ["Test", "Benchmark", "Fuzz", "Example"]
        .iter()
        .any(|prefix| definition.name.starts_with(prefix));
    if definition.kind == SymKind::Fn && context.path.ends_with("_test.go") && test_prefix {
        flags |= FLAG_TEST;
    }
    if definition.kind == SymKind::Fn
        && definition.name == "main"
        && context.package == Some("main")
    {
        flags |= FLAG_ENTRY;
    }
    flags
}

#[cfg(test)]
mod tests {
    #[test]
    fn composite_literal_receivers_keep_their_nominal_type() -> std::io::Result<()> {
        use crate::domain::graph::{Confidence, EdgeKind};
        use crate::infra::testdir::TestDir;

        let root = TestDir::new("go-composite-receivers")?;
        root.write(
            "lib.go",
            concat!(
                "package example\n",
                "type Disk struct { ID int }\n",
                "type Other struct {}\n",
                "type Box[T any] struct { Value T }\n",
                "func (disk Disk) Read() int { return disk.ID }\n",
                "func (other Other) Read() int { return 0 }\n",
                "func (box Box[T]) Read() T { return box.Value }\n",
                "func direct() int { return Disk{ID:1}.Read() }\n",
                "func parenthesized() int { return (Disk{ID:2}).Read() }\n",
                "func pointer() int { return (&Disk{ID:3}).Read() }\n",
                "func variable() int { disk := Disk{ID:4}; return disk.Read() }\n",
                "func different() int { return Other{}.Read() }\n",
                "func makeDisk() Disk { return Disk{ID:5} }\n",
                "func called() int { return makeDisk().Read() }\n",
                "func generic() int { return Box[int]{Value:9}.Read() }\n",
            ),
        )?;
        let graph = crate::resolve::tests::graph_of(root.path())?;
        let mut calls: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .filter_map(|edge| {
                let source = graph.symbols.get(edge.source as usize)?;
                let target = graph.symbols.get(edge.target as usize)?;
                if target.name != "Read" {
                    return None;
                }
                let &(owner, _) = graph
                    .members
                    .iter()
                    .find(|&&(_, member)| member == edge.target)?;
                let owner = graph.symbols.get(owner as usize)?;
                Some((source.name.as_str(), owner.name.as_str(), edge.confidence))
            })
            .collect();
        calls.sort_unstable();
        assert_eq!(
            calls,
            [
                ("called", "Disk", Confidence::Exact),
                ("different", "Other", Confidence::Exact),
                ("direct", "Disk", Confidence::Exact),
                ("generic", "Box", Confidence::Exact),
                ("parenthesized", "Disk", Confidence::Exact),
                ("pointer", "Disk", Confidence::Exact),
                ("variable", "Disk", Confidence::Exact),
            ],
            "{}",
            crate::resolve::tests::render(&graph)
        );
        Ok(())
    }
}
