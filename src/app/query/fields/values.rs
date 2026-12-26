//! Assignment evidence for one requested field. An argument at a call is
//! not evidence that the callee returns that argument.

use std::collections::BTreeMap;
use tree_sitter::{Node, Parser};

use crate::app::query::output::{Value, Writer};
use crate::domain::filetype::FileType;
use crate::extract::lang;

const STEPS: usize = 6;
const WIDTH: usize = 160;

pub(super) fn write(
    writer: &mut Writer,
    path: &str,
    language: FileType,
    source: &str,
    field: &str,
    lines: &BTreeMap<u32, &str>,
) {
    if !matches!(
        language,
        FileType::Python | FileType::TypeScript | FileType::JavaScript
    ) {
        return;
    }
    let Some((_, grammar, _)) = lang::lookup(language, path) else {
        return;
    };
    let mut parser = Parser::new();
    if parser.set_language(&grammar).is_err() {
        return;
    }
    let Some(tree) = parser.parse(source, None) else {
        return;
    };
    let root = tree.root_node();
    let mut starts =
        std::iter::once(0).chain(memchr::memchr_iter(b'\n', source.as_bytes()).map(|i| i + 1));
    let mut previous = 0;
    for (&line, &owner) in lines {
        let Some(start) = starts.nth((line - previous - 1) as usize) else {
            break;
        };
        previous = line;
        let row = source[start..].split('\n').next().unwrap_or_default();
        for (offset, _) in row.match_indices(field) {
            let at = start + offset;
            let Some(name) = root.named_descendant_for_byte_range(at, at + field.len()) else {
                continue;
            };
            if name.byte_range() != (at..at + field.len()) {
                continue;
            }
            let Some(detail) = assignment(name, source, owner) else {
                continue;
            };
            writer.location_line(
                "value",
                path,
                line,
                &format!("+{at} {detail}"),
                &[
                    ("t", Value::Str("value")),
                    ("path", Value::Str(path)),
                    ("line", Value::Int(u64::from(line))),
                    ("byte", Value::Int(at as u64)),
                    ("expression", Value::Str(&detail)),
                    ("conf", Value::Str("exact")),
                ],
            );
        }
    }
}

fn assignment(name: Node<'_>, source: &str, owner: &str) -> Option<String> {
    let member = name.parent()?;
    let receiver = member.child_by_field_name("object")?;
    if !matches!(member.kind(), "attribute" | "member_expression")
        || !matches!(&source[receiver.byte_range()], "self" | "this")
        || member
            .child_by_field_name("attribute")
            .or_else(|| member.child_by_field_name("property"))?
            != name
    {
        return None;
    }
    let write = member.parent()?;
    if !matches!(write.kind(), "assignment" | "assignment_expression")
        || write.child_by_field_name("left")? != member
        || write.has_error()
    {
        return None;
    }
    let value = write.child_by_field_name("right")?;
    let mut detail = format!(
        "{} = {}",
        expression(member, source)?,
        expression(value, source)?
    );
    let mut current = write;
    let mut depth = 0;
    while let Some(parent) = current.parent() {
        depth += 1;
        if depth > 32 {
            return None;
        }
        match parent.kind() {
            "if_statement" => {
                let condition = parent.child_by_field_name("condition")?;
                let when = if parent.child_by_field_name("consequence") == Some(current) {
                    "if"
                } else if parent.child_by_field_name("alternative") == Some(current) {
                    "unless"
                } else {
                    return None;
                };
                detail.push_str(&format!(" {when} {}", expression(condition, source)?));
            }
            "function_definition" | "method_definition" => {
                let mut method = parent;
                if method.parent()?.kind() == "decorated_definition" {
                    method = method.parent()?;
                }
                let class = method.parent()?.parent()?;
                if !matches!(class.kind(), "class_definition" | "class_declaration")
                    || &source[class.child_by_field_name("name")?.byte_range()] != owner
                {
                    return None;
                }
                let params = parent.child_by_field_name("parameters")?;
                if parent.has_error() {
                    return None;
                }
                return Some(inputs(value, params, source, detail));
            }
            "expression_statement" | "statement_block" | "block" | "else_clause" => {}
            _ => return None,
        }
        current = parent;
    }
    None
}

fn inputs<'t>(mut value: Node<'t>, params: Node<'t>, source: &str, mut detail: String) -> String {
    for _ in 0..STEPS {
        let Some(input) = operand(value) else {
            if !matches!(
                value.kind(),
                "number" | "integer" | "string" | "true" | "false" | "none" | "null"
            ) {
                detail.push_str(" <- ?");
            }
            return detail;
        };
        let word = &source[input.byte_range()];
        if matches!(word, "self" | "this") {
            return detail;
        }
        match binding(input, params, word, source) {
            Some((site, Some(rhs))) => {
                let Some(text) = expression(rhs, source) else {
                    detail.push_str(" <- ?");
                    return detail;
                };
                detail.push_str(&format!(
                    " <- :{} {word} = {text}",
                    site.start_position().row + 1
                ));
                value = rhs;
            }
            Some((site, None)) => {
                detail.push_str(&format!(
                    " <- :{} param {word}",
                    site.start_position().row + 1
                ));
                if let Some(default) = site
                    .parent()
                    .and_then(|param| param.child_by_field_name("value"))
                {
                    detail.push_str(" default ");
                    detail.push_str(expression(default, source).unwrap_or("?"));
                }
                return detail;
            }
            None => {
                detail.push_str(&format!(" <- ?{word}"));
                return detail;
            }
        }
    }
    detail.push_str(" <- ?");
    detail
}

fn expression<'s>(node: Node<'_>, source: &'s str) -> Option<&'s str> {
    let text = source.get(node.byte_range())?;
    (text.len() <= WIDTH && !text.chars().any(char::is_control)).then_some(text)
}

/// Follow a single operand only. The printed expression preserves the distinction
/// between a call receiver, an argument and the result assigned to the field.
fn operand(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..STEPS {
        node = match node.kind() {
            "identifier" => return Some(node),
            "attribute" | "member_expression" => node.child_by_field_name("object")?,
            "call" | "call_expression" => {
                let args = node.child_by_field_name("arguments")?;
                match args.named_child_count() {
                    0 => node
                        .child_by_field_name("function")?
                        .child_by_field_name("object")?,
                    1 => args.named_child(0)?,
                    _ => return None,
                }
            }
            _ => return None,
        };
    }
    None
}

/// Stop at an earlier mention we cannot classify. In particular never jump
/// over a branch write, alias escape, shadowing declaration or update.
fn binding<'t>(
    input: Node<'t>,
    params: Node<'t>,
    word: &str,
    source: &str,
) -> Option<(Node<'t>, Option<Node<'t>>)> {
    let mut node = input;
    for _ in 0..64 {
        let parent = node.parent()?;
        if matches!(parent.kind(), "block" | "statement_block")
            && let Some(prev) = node.prev_named_sibling()
        {
            node = prev;
            if prev.is_extra() || !source[prev.byte_range()].contains(word) {
                continue;
            }
            let assign = match prev.kind() {
                "expression_statement" | "lexical_declaration" | "variable_declaration"
                    if prev.named_child_count() == 1 =>
                {
                    prev.named_child(0)?
                }
                _ => return None,
            };
            let (left, right) = match assign.kind() {
                "assignment" | "assignment_expression" => ("left", "right"),
                "variable_declarator" => ("name", "value"),
                _ => return None,
            };
            let target = assign.child_by_field_name(left)?;
            // Storing a projection of the input in a sibling field is not
            // a new binding of the input. Stop at calls or computed targets.
            if matches!(target.kind(), "member_expression" | "attribute")
                && target
                    .child_by_field_name("object")
                    .is_some_and(|object| matches!(&source[object.byte_range()], "this" | "self"))
                && let Some(rhs) = assign.child_by_field_name(right)
                && matches!(rhs.kind(), "member_expression" | "attribute")
                && rhs
                    .child_by_field_name("object")
                    .is_some_and(|object| &source[object.byte_range()] == word)
            {
                continue;
            }
            if target.kind() != "identifier" || &source[target.byte_range()] != word {
                return None;
            }
            return Some((target, Some(assign.child_by_field_name(right)?)));
        }
        if parent.kind() == "if_statement"
            && let Some(condition) = parent.child_by_field_name("condition")
            && source[condition.byte_range()].contains('=')
        {
            return None;
        }
        node = parent;
        if matches!(node.kind(), "function_definition" | "method_definition") {
            let mut cursor = params.walk();
            for param in params.named_children(&mut cursor) {
                let id = match param.kind() {
                    "identifier" => param,
                    "typed_parameter" => param.named_child(0)?,
                    "default_parameter" | "typed_default_parameter" => {
                        param.child_by_field_name("name")?
                    }
                    "required_parameter" | "optional_parameter" => {
                        param.child_by_field_name("pattern")?
                    }
                    _ => continue,
                };
                if &source[id.byte_range()] == word {
                    return Some((id, None));
                }
            }
            break;
        }
    }
    None
}
