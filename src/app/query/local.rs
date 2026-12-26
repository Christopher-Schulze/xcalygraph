//! TypeScript declaration and enclosing function at a cited line or by exact spelling.
//! A local binding never becomes an export or a target of the card's edges.
//! The same cited-line walk identifies JS and TS exits inside protected regions.
//! Rust drop calls also use the selected line, including calls inside closures.

use super::{Value, Writer};
use crate::domain::filetype::FileType;
use crate::extract::lang;
use tree_sitter::{Node, Parser, Tree};

mod bash;
mod rust;

fn parse(path: &str, source: &str, language: FileType) -> Option<Tree> {
    if source.contains('\u{fffd}') {
        return None;
    }
    // Load only the grammar. Compiling extraction queries cannot help a syntax lookup.
    let pack = lang::all_packs().iter().find(|pack| {
        pack.file_type == language
            && (pack.suffixes.is_empty()
                || pack.suffixes.iter().any(|suffix| path.ends_with(suffix)))
    })?;
    let mut parser = Parser::new();
    if parser.set_language(&(pack.language)(path)).is_err() {
        return None;
    }
    parser.parse(source, None)
}

pub(super) fn named(writer: &mut Writer, path: &str, name: &str) {
    let Some(source) = writer.source(path) else {
        return;
    };
    if name.is_empty() || !source.contains(name) {
        return;
    }
    let Some(tree) = parse(path, source, FileType::TypeScript) else {
        return;
    };
    let root = tree.root_node();
    let mut start = 0;
    while let Some(at) = writer.source(path).and_then(|s| s[start..].find(name)) {
        let byte = start + at;
        start = byte + name.len();
        if let Some(node) = root.descendant_for_byte_range(byte, start)
            && node.kind() == "identifier"
            && node.byte_range() == (byte..start)
            && let Some(owner) = enclosing_function(node)
        {
            emit(writer, path, name, node, owner);
            if writer.is_full() {
                return;
            }
        }
    }
}

fn emit(writer: &mut Writer, path: &str, name: &str, node: Node<'_>, owner: Node<'_>) {
    let line = node.start_position().row + 1;
    let byte = node.start_byte();
    let owner_line = owner.start_position().row + 1;
    let owner_byte = owner.start_byte();
    writer.location_line(
        &format!("local {name}"),
        path,
        line as u32,
        &format!("+{byte} in :{owner_line}+{owner_byte}"),
        &[
            ("t", Value::Str("local")),
            ("name", Value::Str(name)),
            ("path", Value::Str(path)),
            ("line", Value::Int(line as u64)),
            ("byte", Value::Int(byte as u64)),
            ("owner_line", Value::Int(owner_line as u64)),
            ("owner_byte", Value::Int(owner_byte as u64)),
            ("conf", Value::Str("exact")),
        ],
    );
}

pub(super) fn write(writer: &mut Writer, path: &str, line: u32, language: FileType) {
    if writer.is_full() || line == 0 {
        return;
    }
    let Some(source) = writer.source(path) else {
        return;
    };
    if (language == FileType::JavaScript && !source.contains("finally"))
        || (language == FileType::Rust && !source.contains("drop"))
        || (language == FileType::Bash
            && !source.contains("trap")
            && !source.contains('(')
            && !source.contains("function"))
    {
        return;
    }
    let Some(tree) = parse(path, source, language) else {
        return;
    };
    let row = line as usize - 1;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.start_position().row <= row && node.end_position().row >= row {
            if language == FileType::TypeScript
                && node.kind() == "identifier"
                && node.start_position().row == row
                && let Some(owner) = enclosing_function(node)
            {
                let Some(name) = writer
                    .source(path)
                    .and_then(|s| s.get(node.byte_range()))
                    .map(str::to_owned)
                else {
                    return;
                };
                emit(writer, path, &name, node, owner);
            }
            if node.start_position().row == row
                && let Some(detail) = match (language, node.kind()) {
                    (FileType::Bash, "command") => writer
                        .source(path)
                        .and_then(|text| bash::command_site(node, text)),
                    (FileType::Rust, "call_expression") => writer
                        .source(path)
                        .and_then(|text| rust::drop_site(node, text)),
                    (
                        FileType::JavaScript | FileType::TypeScript,
                        "return_statement" | "throw_statement",
                    ) => writer.source(path).and_then(|text| exit_scope(node, text)),
                    _ => None,
                }
            {
                super::show::write_scope(writer, path, line, node.start_byte(), &detail);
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

fn callable(kind: &str) -> bool {
    matches!(
        kind,
        "arrow_function"
            | "function_expression"
            | "generator_function"
            | "function_declaration"
            | "generator_function_declaration"
            | "method_definition"
    )
}

fn finalizer(statement: Node<'_>, clause: Node<'_>, source: &str) -> Option<String> {
    let at = |n: Node<'_>| n.start_position().row + 1;
    let body = clause.child_by_field_name("body")?;
    let mut frame = format!("try :{} finally :{}", at(statement), at(clause));
    let mut cursor = body.walk();
    let mut actions = body
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment")
        .peekable();
    for action in actions.by_ref().take(2) {
        if action.kind() == "if_statement"
            && action.child_by_field_name("alternative").is_none()
            && let Some(block) = action.child_by_field_name("consequence")
            && block.kind() == "statement_block"
            && block.named_child_count() == 1
            && let Some(only) = block.named_child(0)
            && only.kind() == "expression_statement"
        {
            let test = action.child_by_field_name("condition")?;
            frame.push_str(&format!(
                " :{} if {} :{} {}",
                at(action),
                super::show::snippet(test, source),
                at(only),
                super::show::snippet(only, source)
            ));
            continue;
        }
        frame.push_str(&format!(
            " :{} {}",
            at(action),
            super::show::snippet(action, source)
        ));
    }
    if actions.peek().is_some() {
        frame.push_str(" …");
    }
    Some(frame)
}

// Only the outer operand determines the await marker. An await inside a
// callback or subexpression says nothing about awaiting the returned result.
fn exit_scope(site: Node<'_>, source: &str) -> Option<String> {
    let mut node = site;
    let mut scopes = Vec::new();
    let mut guards = Vec::new();
    let at = |n: Node<'_>| n.start_position().row + 1;
    while let Some(parent) = node.parent() {
        match parent.kind() {
            kind if callable(kind) => break,
            "class_static_block" | "internal_module" | "ERROR" => return None,
            "try_statement" => {
                if parent.has_error() {
                    return None;
                }
                if parent.child_by_field_name("body") == Some(node)
                    && let Some(handler) = parent.child_by_field_name("handler")
                {
                    guards.push(format!(" handler :{}", at(handler)));
                }
                if let Some(clause) = parent.child_by_field_name("finalizer")
                    && clause != node
                {
                    scopes.push(finalizer(parent, clause, source)?);
                }
            }
            "catch_clause" => guards.push(format!(" catch :{}", at(parent))),
            "if_statement" => {
                let branch = if parent.child_by_field_name("alternative") == Some(node) {
                    "unless"
                } else {
                    "if"
                };
                let test = parent.child_by_field_name("condition")?;
                guards.push(format!(
                    " {branch} :{} {}",
                    at(parent),
                    super::show::snippet(test, source)
                ));
            }
            _ => {}
        }
        node = parent;
    }
    if scopes.is_empty() || site.has_error() {
        return None;
    }
    let mut detail = if site.kind() == "return_statement" {
        "return"
    } else {
        "throw"
    }
    .to_owned();
    let mut operand = site;
    while let Some(child) = operand
        .named_children(&mut operand.walk())
        .find(|n| n.kind() != "comment")
    {
        if child.kind() == "await_expression" {
            detail.push_str(" await");
        }
        if child.kind() != "parenthesized_expression" {
            break;
        }
        operand = child;
    }
    guards.reverse();
    Some(format!(
        "{detail}{} | {}",
        guards.concat(),
        scopes.join(" > ")
    ))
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
            kind if callable(kind) => {
                return (!outer.has_error()).then_some(outer);
            }
            "class_static_block" | "internal_module" | "ERROR" => return None,
            _ => outer = outer.parent()?,
        }
    }
}
