//! TypeScript declaration and enclosing function at a cited line.
//! A local binding never becomes an export or a target of the card's edges.

use super::{Value, Writer};
use crate::domain::filetype::FileType;
use crate::extract::lang;
use tree_sitter::{Node, Parser};

pub(super) fn write(writer: &mut Writer, path: &str, line: u32) {
    if writer.is_full() || line == 0 {
        return;
    }
    let Some(source) = writer.source(path) else {
        return;
    };
    if source.contains('\u{fffd}') {
        return;
    }
    // Load only the grammar. Compiling extraction queries cannot help a syntax lookup.
    let Some(pack) = lang::all_packs().iter().find(|pack| {
        pack.file_type == FileType::TypeScript
            && (pack.suffixes.is_empty()
                || pack.suffixes.iter().any(|suffix| path.ends_with(suffix)))
    }) else {
        return;
    };
    let mut parser = Parser::new();
    if parser.set_language(&(pack.language)(path)).is_err() {
        return;
    }
    let Some(tree) = parser.parse(source, None) else {
        return;
    };
    let row = line as usize - 1;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.start_position().row <= row && node.end_position().row >= row {
            if node.kind() == "identifier"
                && node.start_position().row == row
                && let Some(owner) = enclosing_function(node)
            {
                let byte = node.start_byte();
                let owner_line = owner.start_position().row + 1;
                let owner_byte = owner.start_byte();
                let Some(name) = writer
                    .source(path)
                    .and_then(|s| s.get(node.byte_range()))
                    .map(str::to_owned)
                else {
                    return;
                };
                writer.location_line(
                    &format!("local {name}"),
                    path,
                    line,
                    &format!("+{byte} in :{owner_line}+{owner_byte}"),
                    &[
                        ("t", Value::Str("local")),
                        ("name", Value::Str(&name)),
                        ("path", Value::Str(path)),
                        ("line", Value::Int(u64::from(line))),
                        ("byte", Value::Int(byte as u64)),
                        ("owner_line", Value::Int(owner_line as u64)),
                        ("owner_byte", Value::Int(owner_byte as u64)),
                        ("conf", Value::Str("exact")),
                    ],
                );
            }
            if cursor.goto_first_child() {
                continue;
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

fn enclosing_function(name: Node<'_>) -> Option<Node<'_>> {
    let declaration = name.parent()?;
    if declaration.child_by_field_name("name")? != name || declaration.has_error() {
        return None;
    }
    match declaration.kind() {
        "function_declaration" | "generator_function_declaration" => {}
        "variable_declarator" => {
            let mut value = declaration.child_by_field_name("value")?;
            while value.kind() == "parenthesized_expression" {
                value = value
                    .named_children(&mut value.walk())
                    .find(|child| child.kind() != "comment")?;
            }
            if !matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            ) {
                return None;
            }
        }
        _ => return None,
    }
    let mut outer = declaration.parent()?;
    loop {
        match outer.kind() {
            "arrow_function"
            | "function_expression"
            | "generator_function"
            | "function_declaration"
            | "generator_function_declaration"
            | "method_definition" => {
                return (!outer.has_error()).then_some(outer);
            }
            "class_static_block" | "internal_module" | "ERROR" => return None,
            _ => outer = outer.parent()?,
        }
    }
}
