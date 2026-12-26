//! A call spelled drop, its lexical context and its next sibling statement.
//! Names alone establish neither the resolved callee nor successful destruction.

use super::super::show::snippet;
use crate::domain::filetype::contains_word;
use tree_sitter::Node;

fn line(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

pub(super) fn drop_site(call: Node<'_>, source: &str) -> Option<String> {
    let statement = call.parent()?;
    if statement.kind() != "expression_statement"
        || statement.parent()?.kind() != "block"
        || statement.has_error()
    {
        return None;
    }
    let name = &source[call.child_by_field_name("function")?.byte_range()];
    if !matches!(
        name.trim_start_matches("::"),
        "drop" | "std::mem::drop" | "core::mem::drop"
    ) {
        return None;
    }
    let args = call.child_by_field_name("arguments")?;
    let mut walk = args.walk();
    let mut values = args.named_children(&mut walk).filter(|n| !n.is_extra());
    let arg = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let mut detail = snippet(call, source);
    if arg.kind() == "identifier" {
        let word = source[arg.byte_range()].trim_start_matches("r#");
        if let Some(binding) = preceding_let(statement, source, word) {
            detail.push_str(&format!(
                " | :{} {}",
                line(binding),
                snippet(binding, source)
            ));
            if let Some(value) = binding.child_by_field_name("value")
                && value.kind() == "match_expression"
                && let Some(body) = value.child_by_field_name("body")
            {
                for arm in body.named_children(&mut body.walk()) {
                    if arm
                        .child_by_field_name("value")
                        .is_some_and(|v| v.kind() == "return_expression")
                    {
                        detail.push_str(&format!(" :{} {}", line(arm), snippet(arm, source)));
                    }
                }
            }
        } else {
            detail.push_str(" | let?");
        }
    }
    let mut child = statement;
    while let Some(parent) = child.parent() {
        match parent.kind() {
            "if_expression" if parent.child_by_field_name("condition") != Some(child) => {
                let branch = if parent.child_by_field_name("alternative") == Some(child) {
                    "unless"
                } else {
                    "if"
                };
                detail.push_str(&format!(
                    " | {branch} :{} {}",
                    line(parent),
                    snippet(parent.child_by_field_name("condition")?, source)
                ));
            }
            "closure_expression" | "async_block" => {
                let kind = if parent.kind() == "async_block" {
                    "async"
                } else {
                    "closure"
                };
                detail.push_str(&format!(" | {kind} :{}", line(parent)));
                break;
            }
            "function_item" => break,
            _ => {}
        }
        child = parent;
    }
    if let Some(action) = following_action(statement) {
        detail.push_str(&format!(
            " | next :{} {}",
            line(action),
            snippet(action, source)
        ));
    }
    Some(detail)
}

fn following_action(statement: Node<'_>) -> Option<Node<'_>> {
    let mut next = statement.next_named_sibling();
    while let Some(node) = next {
        if !node.is_extra() {
            let mut action = node;
            if node.kind() == "expression_statement" {
                action = node.named_child(0)?;
            }
            if action.kind() == "unsafe_block" {
                let block = action
                    .named_children(&mut action.walk())
                    .find(|n| n.kind() == "block")?;
                if let Some(first) = block
                    .named_children(&mut block.walk())
                    .find(|n| !n.is_extra())
                {
                    action = first;
                }
            }
            return Some(action);
        }
        next = node.next_named_sibling();
    }
    None
}

// Only sibling declarations on the enclosing block chain are candidates.
// Never cross an intervening pattern that could introduce the same name.
fn preceding_let<'a>(mut node: Node<'a>, source: &str, word: &str) -> Option<Node<'a>> {
    let mentions = |n: Node<'_>| contains_word(&source[n.byte_range()], word);
    let same = |n: Node<'_>| {
        n.kind() == "identifier" && source[n.byte_range()].trim_start_matches("r#") == word
    };
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "block" => {
                let mut prior = node.prev_named_sibling();
                while let Some(item) = prior {
                    if item.kind() == "let_declaration" {
                        let pattern = item.child_by_field_name("pattern")?;
                        if mentions(pattern) {
                            let simple = same(pattern)
                                || (pattern.kind() == "tuple_pattern"
                                    && pattern.named_children(&mut pattern.walk()).any(same));
                            return (simple && !item.has_error()).then_some(item);
                        }
                    }
                    prior = item.prev_named_sibling();
                }
            }
            "closure_expression" if mentions(parent.child_by_field_name("parameters")?) => {
                return None;
            }
            "for_expression" | "match_arm" if mentions(parent.child_by_field_name("pattern")?) => {
                return None;
            }
            "if_expression" | "while_expression"
                if parent.child_by_field_name("consequence") == Some(node)
                    || parent.child_by_field_name("body") == Some(node) =>
            {
                let test = parent.child_by_field_name("condition")?;
                if test.kind() == "let_condition" && mentions(test.child_by_field_name("pattern")?)
                    || test.kind() == "let_chain" && mentions(test)
                {
                    return None;
                }
            }
            "function_item" | "const_block" | "ERROR" => return None,
            _ => {}
        }
        node = parent;
    }
    None
}
