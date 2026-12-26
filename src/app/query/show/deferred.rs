//! Go registration sites in unwind order, conditional on reaching them.
//! An earlier return can bypass registration. Invocation and success differ.

use super::{Index, Node as Subject, Value, Writer, snippet};
use crate::domain::{facts::SymKind, filetype::FileType};
use crate::extract::lang;
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

struct Registration {
    line: u32,
    byte: usize,
    detail: String,
}

pub(super) fn write(index: &Index, writer: &mut Writer, node: u32, all: bool) {
    let Subject::Symbol(symbol) = index.node(node) else {
        return;
    };
    if !matches!(symbol.kind(), SymKind::Fn | SymKind::Method)
        || writer.is_full()
        || index.file_of(node).file_type() != Some(FileType::Go)
    {
        return;
    }
    let path = index.path_of(node);
    let Some((offset, source)) = writer.source(path).and_then(|text| {
        let (offset, source) = super::function_lines(text, symbol.line, symbol.end_line)?;
        // Lossy decoding before the declaration can shift every byte witness.
        (!text[..offset].contains('\u{fffd}')).then_some((offset, source))
    }) else {
        return;
    };
    let Some(entries) = registrations(source, index.string(symbol.name), symbol.line, offset, all)
    else {
        return;
    };
    for entry in entries {
        writer.location_line(
            "defer",
            path,
            entry.line,
            &format!("+{} {}", entry.byte, entry.detail),
            &[
                ("t", Value::Str("defer")),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(entry.line))),
                ("byte", Value::Int(entry.byte as u64)),
                ("text", Value::Str(&entry.detail)),
                ("conf", Value::Str("exact")),
            ],
        );
    }
}

fn registrations(
    source: &str,
    name: &str,
    line: u32,
    offset: usize,
    all: bool,
) -> Option<Vec<Registration>> {
    if !source.contains("defer") || source.contains('\u{fffd}') {
        return None;
    }
    let pack = lang::all_packs()
        .iter()
        .find(|pack| pack.file_type == FileType::Go)?;
    let mut parser = Parser::new();
    parser.set_language(&(pack.language)("")).ok()?;
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    let mut walk = root.walk();
    let mut matches = root.named_children(&mut walk).filter(|child| {
        matches!(child.kind(), "function_declaration" | "method_declaration")
            && child
                .child_by_field_name("name")
                .is_some_and(|id| &source[id.byte_range()] == name)
    });
    let function = matches.next()?;
    if matches.next().is_some() || function.has_error() {
        return None;
    }
    let body = function.child_by_field_name("body")?;
    let mut calls = Vec::new();
    let mut bindings = Bindings::default();
    let mut returns = Vec::new();
    let mut uncertain = false;
    let mut cursor = body.walk();
    'visit: loop {
        let node = cursor.node();
        match node.kind() {
            "defer_statement" => {
                let action = node
                    .named_children(&mut node.walk())
                    .find(|child| child.kind() != "comment")?;
                calls.push((node, action, bindings.lookup(action, source)));
            }
            "short_var_declaration"
            | "range_clause"
            | "receive_statement"
            | "var_spec"
            | "type_case"
            | "default_case"
            | "type_alias"
            | "type_spec"
            | "const_spec" => {
                bindings.record(node, source);
                if cursor.goto_first_child() {
                    continue;
                }
            }
            "return_statement" => returns.push(node),
            "goto_statement" | "fallthrough_statement" => uncertain = true,
            "func_literal" => {}
            _ if cursor.goto_first_child() => continue,
            _ => {}
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'visit;
            }
        }
    }
    if calls.is_empty() {
        return None;
    }
    let mut entries = Vec::with_capacity(calls.len());
    // Each return belongs to one source interval, never to every later defer.
    // Keeping alternatives separate also avoids a quadratic answer for --all.
    let mut previous = 0;
    for (call, action, binding) in calls {
        let mut detail = if action
            .child_by_field_name("function")
            .is_some_and(|f| f.kind() == "func_literal")
        {
            format!("closure to :{}", line + action.end_position().row as u32)
        } else {
            snippet(action, source)
        };
        let (condition, repeated) = context(call, source, line)?;
        uncertain |= repeated;
        detail.push_str(&condition);
        let before = returns.partition_point(|exit| exit.start_byte() < call.start_byte());
        if before > previous {
            detail.push_str(" | earlier return");
            let first = if all {
                previous
            } else {
                previous.max(before.saturating_sub(3))
            };
            if first > previous {
                detail.push_str(&format!(" +{}", first - previous));
            }
            for &exit in &returns[first..before] {
                let (guard, _) = context(exit, source, line)?;
                detail.push_str(&format!(
                    " :{}+{}{guard}",
                    line + exit.start_position().row as u32,
                    offset + exit.start_byte()
                ));
            }
            previous = before;
        }
        if let Some(write) = binding {
            detail.push_str(&format!(
                " | :{} {}",
                line + write.start_position().row as u32,
                snippet(write, source)
            ));
        }
        entries.push(Registration {
            line: line + call.start_position().row as u32,
            byte: offset + call.start_byte(),
            detail,
        });
    }
    if uncertain {
        for entry in &mut entries {
            entry.detail.push_str(" | order?");
        }
    } else {
        entries.reverse();
    }
    Some(entries)
}

// Latest visible := syntax per root name, never a claim about the current value.
// Other declarations hide outer writes. Discard expired scopes lazily on use.
#[derive(Default)]
struct Bindings<'source, 'tree> {
    names: HashMap<&'source str, Vec<Binding<'tree>>>,
}

struct Binding<'tree> {
    end: usize,
    write: Option<Node<'tree>>,
}

impl<'source, 'tree> Bindings<'source, 'tree> {
    fn record(&mut self, node: Node<'tree>, source: &'source str) {
        let mut scope = node;
        while !matches!(
            scope.kind(),
            "statement_list"
                | "if_statement"
                | "for_statement"
                | "communication_case"
                | "type_case"
                | "default_case"
                | "expression_switch_statement"
                | "type_switch_statement"
        ) {
            let Some(parent) = scope.parent() else { return };
            scope = parent;
        }
        let write = (node.kind() == "short_var_declaration").then_some(node);
        let mut record = |id: Node<'tree>| {
            let name = &source[id.byte_range()];
            if name != "_" {
                self.names.entry(name).or_default().push(Binding {
                    end: scope.end_byte(),
                    write,
                });
            }
        };
        let alias = match node.kind() {
            "type_case" | "default_case" => {
                node.parent().and_then(|p| p.child_by_field_name("alias"))
            }
            _ => None,
        };
        if let Some(list) = node.child_by_field_name("left").or(alias) {
            for id in list
                .named_children(&mut list.walk())
                .filter(|id| id.kind() == "identifier")
            {
                record(id);
            }
        } else {
            for id in node.children_by_field_name("name", &mut node.walk()) {
                record(id);
            }
        }
    }

    fn lookup(&mut self, action: Node<'tree>, source: &str) -> Option<Node<'tree>> {
        let mut root = action.child_by_field_name("function")?;
        while root.kind() == "selector_expression" {
            root = root.child_by_field_name("operand")?;
        }
        if root.kind() != "identifier" {
            return None;
        }
        let stack = self.names.get_mut(&source[root.byte_range()])?;
        while stack
            .last()
            .is_some_and(|binding| binding.end <= action.start_byte())
        {
            stack.pop();
        }
        stack.last()?.write
    }
}

fn context(mut node: Node<'_>, source: &str, line: u32) -> Option<(String, bool)> {
    let mut guards = Vec::new();
    let mut repeated = false;
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "if_statement" => {
                let test = snippet(parent.child_by_field_name("condition")?, source);
                let branch = if Some(node) == parent.child_by_field_name("alternative") {
                    "unless"
                } else {
                    "if"
                };
                let site = line + parent.start_position().row as u32;
                guards.push(format!(" {branch} :{site} {test}"));
            }
            "expression_case" => guards.push(format!(
                " case {}",
                snippet(parent.child_by_field_name("value")?, source)
            )),
            "default_case" => guards.push(" default".to_owned()),
            "communication_case" => guards.push(format!(
                " case {}",
                snippet(parent.child_by_field_name("communication")?, source)
            )),
            "type_case" => guards.push(format!(
                " case :{}",
                line + parent.start_position().row as u32
            )),
            "for_statement" => {
                guards.push(" in loop".to_owned());
                repeated = true;
            }
            "function_declaration" | "method_declaration" => break,
            _ => {}
        }
        node = parent;
    }
    guards.reverse();
    Some((guards.concat(), repeated))
}
