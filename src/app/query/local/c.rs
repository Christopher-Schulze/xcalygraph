//! Direct C jumps. Labels are function-local even when nested in a block.

use super::super::show::snippet;
use tree_sitter::Node;

pub(super) fn jump(site: Node<'_>, source: &str) -> Option<String> {
    let name = source.get(site.child_by_field_name("label")?.byte_range())?;
    if site.has_error() || name.is_empty() {
        return None;
    }
    let mut guards = Vec::new();
    let mut node = site;
    let owner = loop {
        let parent = node.parent()?;
        match parent.kind() {
            "function_definition" => break parent,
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
    guards.reverse();
    let mut result = format!(
        "goto {name}{} | label :{}",
        guards.concat(),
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
