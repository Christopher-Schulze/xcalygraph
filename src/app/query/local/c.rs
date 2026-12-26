//! Function-local C labels and block-local C++ declarations at a cited exit.

use super::super::show::snippet;
use tree_sitter::Node;

pub(super) fn exit_scope(site: Node<'_>, source: &str) -> Option<String> {
    if site.has_error() {
        return None;
    }
    let returning = site.kind() == "return_statement";
    let mut locals = Vec::new();
    let mut guards = Vec::new();
    let mut node = site;
    let owner = loop {
        let parent = node.parent()?;
        match parent.kind() {
            "function_definition" | "lambda_expression" => break parent,
            "compound_statement" if returning => {
                for decl in
                    std::iter::successors(node.prev_named_sibling(), Node::prev_named_sibling)
                {
                    if local_declaration(decl) {
                        locals.push(format!(
                            "decl :{} {}",
                            decl.start_position().row + 1,
                            snippet(decl, source)
                        ));
                    }
                }
            }
            "ERROR" => return None,
            "if_statement" => {
                let branch = if parent.child_by_field_name("alternative") == Some(node) {
                    "unless"
                } else if parent.child_by_field_name("consequence") == Some(node) {
                    "if"
                } else {
                    return None;
                };
                let test = parent.child_by_field_name("condition")?;
                // Keep a comparison wrapped onto the following line.
                let raw = source.get(test.byte_range())?;
                let condition = if raw.len() <= 240
                    && raw.contains('\n')
                    && !raw.contains("//")
                    && !raw.contains('\\')
                {
                    raw.lines().map(str::trim).collect::<Vec<_>>().join(" ")
                } else {
                    snippet(test, source)
                };
                guards.push(format!(
                    " {branch} :{} {condition}",
                    parent.start_position().row + 1
                ));
            }
            _ => {}
        }
        node = parent;
    };
    guards.reverse();
    if returning {
        return (!locals.is_empty())
            .then(|| format!("return{} | {}", guards.concat(), locals.join(" > ")));
    }
    jump(site, owner, &guards.concat(), source)
}

fn jump(site: Node<'_>, owner: Node<'_>, guards: &str, source: &str) -> Option<String> {
    let name = source.get(site.child_by_field_name("label")?.byte_range())?;
    if name.is_empty() {
        return None;
    }
    let body = owner.child_by_field_name("body")?;
    let text = source.get(body.byte_range())?;
    if text.contains("__label__") {
        return None;
    }
    // Narrow to spelling hits, then require a unique declaration in this function.
    let mut labels = text.match_indices(name).filter_map(|(offset, _)| {
        let start = body.start_byte() + offset;
        let id = body.descendant_for_byte_range(start, start + name.len())?;
        let label = id.parent()?;
        (id.byte_range() == (start..start + name.len())
            && label.kind() == "labeled_statement"
            && label.child_by_field_name("label") == Some(id)
            && std::iter::successors(label.parent(), Node::parent)
                .find(|n| n.kind() == "function_definition")
                == Some(owner))
        .then_some(label)
    });
    let label = labels.next()?;
    if labels.next().is_some() || label.has_error() {
        return None;
    }
    let mut result = format!(
        "goto {name}{guards} | label :{}",
        label.start_position().row + 1
    );
    let first = label
        .named_children(&mut label.walk())
        .filter(|n| !n.is_extra())
        .nth(1)?;
    let following = std::iter::successors(label.next_named_sibling(), Node::next_named_sibling)
        .filter(|n| !n.is_extra());
    for (i, action) in std::iter::once(first).chain(following).enumerate() {
        if i == 3 || action.has_error() || action.kind() == "labeled_statement" {
            result.push_str(" …");
            break;
        }
        result.push_str(&format!(
            " :{} {}",
            action.start_position().row + 1,
            snippet(action, source)
        ));
        if matches!(
            action.kind(),
            "return_statement" | "goto_statement" | "break_statement" | "continue_statement"
        ) {
            break;
        }
    }
    Some(result)
}

// Keep the declaration as evidence. Its type alone cannot prove ownership.
fn local_declaration(decl: Node<'_>) -> bool {
    if decl.kind() != "declaration"
        || decl.has_error()
        || decl
            .named_children(&mut decl.walk())
            .any(|n| n.kind() == "storage_class_specifier")
    {
        return false;
    }
    let mut cursor = decl.walk();
    let mut bindings = decl.children_by_field_name("declarator", &mut cursor);
    let Some(binding) = bindings.next() else {
        return false;
    };
    if bindings.next().is_some()
        || binding
            .child_by_field_name("declarator")
            .is_none_or(|id| id.kind() != "identifier")
    {
        return false;
    }
    match binding.kind() {
        "init_declarator" => {
            binding
                .child_by_field_name("value")
                .is_some_and(|v| matches!(v.kind(), "argument_list" | "initializer_list"))
                && !binding
                    .children(&mut binding.walk())
                    .any(|n| n.kind() == "=")
        }
        // Guard g(p) can be parsed as a prototype until p is resolved.
        "function_declarator" => binding
            .child_by_field_name("parameters")
            .is_some_and(|params| {
                params.named_child_count() > 0
                    && params.named_children(&mut params.walk()).all(|arg| {
                        arg.kind() == "parameter_declaration"
                            && arg.named_child_count() == 1
                            && arg
                                .child_by_field_name("type")
                                .is_some_and(|t| t.kind() == "type_identifier")
                    })
            }),
        _ => false,
    }
}
