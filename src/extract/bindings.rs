//! Source-proven activation and lexical limits of receiver bindings.

use std::ops::Range;

use tree_sitter::Node;

/// Byte visibility for the Rust and ECMAScript binding forms emitted by their queries.
pub(super) fn visibility(path: &str, binding: Node<'_>) -> Option<Range<u32>> {
    let rust = path.ends_with(".rs");
    let go = path.ends_with(".go");
    let javascript = javascript(path);
    if !rust && !javascript && !go {
        return None;
    }
    if go {
        if binding.kind() != "for_statement" {
            return None;
        }
        let mut cursor = binding.walk();
        let clause = binding
            .named_children(&mut cursor)
            .find(|child| child.kind() == "range_clause")?;
        return bytes(clause.end_byte(), binding.end_byte());
    }
    if rust && matches!(binding.kind(), "identifier" | "shorthand_field_identifier") {
        return pattern_visibility(binding);
    }
    if (javascript && binding.kind() == "for_in_statement")
        || (rust && binding.kind() == "for_expression")
    {
        let start = u32::try_from(binding.child_by_field_name("body")?.start_byte()).ok()?;
        let end = u32::try_from(binding.end_byte()).ok()?;
        return (start < end).then_some(start..end);
    }
    let local = matches!(binding.kind(), "let_declaration" | "variable_declarator");
    let function_scoped = binding
        .parent()
        .is_some_and(|parent| parent.kind() == "variable_declaration");
    let mut parent = binding.parent();
    while let Some(node) = parent {
        let function = matches!(
            node.kind(),
            "function_item"
                | "closure_expression"
                | "function_declaration"
                | "generator_function_declaration"
                | "function_expression"
                | "generator_function"
                | "arrow_function"
                | "method_definition"
        );
        let block = local
            && !function_scoped
            && matches!(
                node.kind(),
                "block" | "statement_block" | "for_statement" | "for_in_statement"
            );
        if function || block || node.kind() == "program" {
            let start = u32::try_from(binding.end_byte()).ok()?;
            let end = u32::try_from(node.end_byte()).ok()?;
            return (start < end).then_some(start..end);
        }
        parent = node.parent();
    }
    None
}

/// A pattern name lives from the end of its pattern's value to the end of the arm, consequence,
/// loop body, closure or, for `let ... else`, of the enclosing block.
fn pattern_visibility(name: Node<'_>) -> Option<Range<u32>> {
    let mut node = name.parent();
    let mut scrutinee_end = None;
    while let Some(current) = node {
        let limit = match current.kind() {
            "token_tree" => return bytes(name.end_byte(), current.end_byte()),
            "match_arm" => {
                let start = name.end_byte();
                return bytes(start, current.end_byte());
            }
            "for_expression" if scrutinee_end.is_none() => {
                return bytes(
                    current.child_by_field_name("body")?.start_byte(),
                    current.end_byte(),
                );
            }
            "closure_expression" if scrutinee_end.is_none() => {
                return bytes(name.end_byte(), current.end_byte());
            }
            "let_condition" => {
                scrutinee_end.get_or_insert(current.end_byte());
                None
            }
            "let_declaration" => {
                scrutinee_end.get_or_insert(current.end_byte());
                None
            }
            "if_expression" => current.child_by_field_name("consequence"),
            "while_expression" => current.child_by_field_name("body"),
            "block" if scrutinee_end.is_some() => Some(current),
            _ => None,
        };
        if let (Some(limit), Some(start)) = (limit, scrutinee_end) {
            return bytes(start, limit.end_byte());
        }
        node = current.parent();
    }
    None
}

fn bytes(start: usize, end: usize) -> Option<Range<u32>> {
    let (start, end) = (u32::try_from(start).ok()?, u32::try_from(end).ok()?);
    (start < end).then_some(start..end)
}

pub(super) fn javascript(path: &str) -> bool {
    let extension = path.rsplit('.').next().unwrap_or_default();
    [
        "ts", "tsx", "mts", "cts", "ets", "js", "jsx", "mjs", "cjs", "vue", "svelte", "astro",
        "html", "htm",
    ]
    .iter()
    .any(|candidate| extension.eq_ignore_ascii_case(candidate))
}

/// Element type of a declared ECMAScript array or standard iterable annotation. Nested containers
/// stay unknown: the normalized name could not tell the element from its own element.
pub(super) fn declared_element<'tree>(
    path: &str,
    annotation: Node<'tree>,
    source: &[u8],
) -> Option<Node<'tree>> {
    if path.ends_with(".rs") {
        return rust_element(annotation, source);
    }
    if !javascript(path) {
        return None;
    }
    let element = container_element(annotation, source)?;
    container_element(element, source)
        .is_none()
        .then_some(element)
}

/// Element of a Rust slice, array or proven standard `Vec`, behind references.
fn rust_element<'tree>(node: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    match node.kind() {
        "reference_type" => rust_element(node.child_by_field_name("type")?, source),
        "array_type" => node.child_by_field_name("element"),
        "generic_type" => {
            let name = node.child_by_field_name("type")?.utf8_text(source).ok()?;
            ((name == "std::vec::Vec" && !rust_name_shadowed(node, "std", source))
                || (name == "alloc::vec::Vec" && !rust_name_shadowed(node, "alloc", source))
                || (name == "Vec" && !rust_name_shadowed(node, "Vec", source)))
            .then(|| node.child_by_field_name("type_arguments")?.named_child(0))
            .flatten()
        }
        _ => None,
    }
}

/// A declaration or import in the same Rust module or an enclosing block may shadow the prelude.
fn rust_name_shadowed(node: Node<'_>, name: &str, source: &[u8]) -> bool {
    let mut current = Some(node);
    while let Some(scope) = current {
        if matches!(scope.kind(), "source_file" | "declaration_list" | "block") {
            let mut cursor = scope.walk();
            if scope.named_children(&mut cursor).any(|item| {
                if item.kind() == "use_declaration" {
                    let Some(argument) = item.child_by_field_name("argument") else {
                        return true;
                    };
                    let Ok(text) = argument.utf8_text(source) else {
                        return true;
                    };
                    let standard_root = match text {
                        "std::vec::Vec" => Some("std"),
                        "alloc::vec::Vec" => Some("alloc"),
                        _ => None,
                    };
                    if standard_root == Some(name)
                        || (name == "Vec"
                            && standard_root
                                .is_some_and(|root| !rust_name_shadowed(node, root, source)))
                    {
                        return false;
                    }
                    return text.contains('*')
                        || text
                            .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                            .any(|word| word == name);
                }
                matches!(
                    item.kind(),
                    "struct_item"
                        | "enum_item"
                        | "union_item"
                        | "type_item"
                        | "trait_item"
                        | "mod_item"
                        | "extern_crate_declaration"
                ) && item
                    .child_by_field_name("alias")
                    .or_else(|| item.child_by_field_name("name"))
                    .and_then(|declared| declared.utf8_text(source).ok())
                    .is_some_and(|declared| declared.trim_start_matches("r#") == name)
            }) {
                return true;
            }
            if scope.kind() == "declaration_list"
                && scope
                    .parent()
                    .is_some_and(|parent| parent.kind() == "mod_item")
            {
                break;
            }
        }
        current = scope.parent();
    }
    false
}

fn container_element<'tree>(node: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    match node.kind() {
        "readonly_type" => container_element(node.named_child(0)?, source),
        "array_type" => node.named_child(0),
        "generic_type" => {
            let name = node.child_by_field_name("name")?.utf8_text(source).ok()?;
            if file_declares(node, name, source) {
                return None;
            }
            matches!(
                name,
                "Array" | "ReadonlyArray" | "Set" | "ReadonlySet" | "Iterable" | "IterableIterator"
            )
            .then(|| node.child_by_field_name("type_arguments")?.named_child(0))
            .flatten()
        }
        _ => None,
    }
}

/// A class, interface, type or import of `name` in this file shadows the standard container.
fn file_declares(node: Node<'_>, name: &str, source: &[u8]) -> bool {
    let mut root = node;
    while let Some(parent) = root.parent() {
        root = parent;
    }
    let names = |item: Node<'_>| {
        item.child_by_field_name("name")
            .and_then(|found| found.utf8_text(source).ok())
            == Some(name)
    };
    let mut walker = root.walk();
    root.named_children(&mut walker)
        .any(|item| match item.kind() {
            "import_statement" => item.utf8_text(source).is_ok_and(|text| {
                text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$'))
                    .any(|word| word == name)
            }),
            "export_statement" => item.child_by_field_name("declaration").is_some_and(names),
            "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "type_alias_declaration" => names(item),
            _ => false,
        })
}
