//! Go registration sites in unwind order, conditional on reaching them.
//! An earlier return can bypass registration. Invocation and success differ.

use super::{Index, Node as Subject, Value, Writer, snippet};
use crate::domain::{facts::SymKind, filetype::FileType};
use crate::extract::lang;
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

struct Site {
    line: u32,
    byte: usize,
    detail: String,
}

pub(super) fn write(
    index: &Index,
    writer: &mut Writer,
    node: u32,
    selected: Option<u32>,
    all: bool,
) {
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
    let Some((entries, exit)) = registrations(
        source,
        index.string(symbol.name),
        symbol.line,
        offset,
        all,
        selected,
    ) else {
        return;
    };
    if let Some(exit) = exit {
        super::write_scope(writer, path, exit.line, exit.byte, &exit.detail);
    }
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
    selected: Option<u32>,
) -> Option<(Vec<Site>, Option<Site>)> {
    if source.contains('\u{fffd}') {
        return None;
    }
    if !source.contains("defer") {
        let row = selected?.checked_sub(line)?;
        if !source.contains("error") || !source.lines().nth(row as usize)?.contains("return") {
            return None;
        }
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
    let mut jumps = Vec::new();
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
            "break_statement" | "continue_statement" => jumps.push(node.start_byte()),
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
    if calls.is_empty() && selected.is_none() {
        return None;
    }
    let exit = (|| {
        let exit = if let Some(selected) = selected {
            let mut matches = returns
                .iter()
                .copied()
                .filter(|r| line + r.start_position().row as u32 == selected);
            let exit = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            exit
        } else {
            // On a symbol card show only the outer trailing return, never an arbitrary arm.
            let exit = *returns.last()?;
            let list = exit.parent()?;
            if list.parent()? != body
                || list.named_child(list.named_child_count().checked_sub(1)? as u32)? != exit
                || !calls.iter().any(|(_, action, _)| {
                    action
                        .child_by_field_name("function")
                        .is_some_and(|f| f.kind() == "func_literal")
                })
            {
                return None;
            }
            exit
        };
        let (guard, _) = context(exit, source, line)?;
        let mut detail = format!("return{guard}");
        if let Some(pending) = pending_error(function, exit, source, line, selected.is_some()) {
            detail.push_str(" | ");
            detail.push_str(&pending);
        } else if selected.is_none() || calls.is_empty() {
            return None;
        }
        for (call, _, _) in calls.iter().rev() {
            let (state, end) = if uncertain {
                ("unknown", None)
            } else {
                registration_at(*call, exit, &jumps)
            };
            detail.push_str(&format!(
                " | {state} :{}+{}",
                line + call.start_position().row as u32,
                offset + call.start_byte()
            ));
            if let Some(last) = end {
                detail.push_str(&format!(
                    " ends :{}+{}",
                    line + last.start_position().row as u32,
                    offset + last.start_byte()
                ));
            }
        }
        Some(Site {
            line: line + exit.start_position().row as u32,
            byte: offset + exit.start_byte(),
            detail,
        })
    })();
    let cite_guards = all || selected.is_none() || exit.is_none();
    let mut entries = Vec::with_capacity(calls.len());
    // Each return belongs to one source interval, never to every later defer.
    // Keeping alternatives separate also avoids a quadratic answer for --all.
    let mut previous = 0;
    for (call, action, binding) in calls {
        let literal = action
            .child_by_field_name("function")
            .filter(|f| f.kind() == "func_literal");
        let mut detail = if literal.is_some() {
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
                let guard = if cite_guards {
                    context(exit, source, line)?.0
                } else {
                    String::new()
                };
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
        if let Some(function) = literal {
            // Keep arguments with their parameters, but omit empty func() scaffolding.
            let excerpt = if function
                .child_by_field_name("parameters")?
                .named_child_count()
                == 0
                && function.child_by_field_name("result").is_none()
            {
                let body = function.child_by_field_name("body")?;
                body.named_children(&mut body.walk())
                    .find(|n| n.kind() == "statement_list")
            } else {
                Some(action)
            };
            if let Some(excerpt) = excerpt {
                detail.push_str(" |");
                super::source_lines(
                    &mut detail,
                    &source[excerpt.byte_range()],
                    line + excerpt.start_position().row as u32,
                );
            }
        }
        entries.push(Site {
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
    Some((entries, exit))
}

// Pair a return with one declared error slot before any deferred calls run.
// Count grouped names separately. A multi-result call has no per-slot syntax.
fn pending_error(
    function: Node<'_>,
    exit: Node<'_>,
    source: &str,
    line: u32,
    selected: bool,
) -> Option<String> {
    let results = function.child_by_field_name("result")?;
    let mut slot = None;
    let mut count = 0;
    if results.kind() == "parameter_list" {
        for parameter in results.named_children(&mut results.walk()) {
            if parameter.kind() == "comment" {
                continue;
            }
            let ty = parameter.child_by_field_name("type")?;
            let mut cursor = parameter.walk();
            let mut names = parameter.children_by_field_name("name", &mut cursor);
            let name = names.next().map(|id| &source[id.byte_range()]);
            let width = 1 + names.count();
            if &source[ty.byte_range()] == "error" {
                if slot.is_some() || width != 1 || name == Some("_") {
                    return None;
                }
                slot = Some((count, name));
            }
            count += width;
        }
    } else if &source[results.byte_range()] == "error" {
        slot = Some((0, None));
        count = 1;
    }
    let (position, name) = slot?;
    let mut detail = match name {
        Some(name) => format!("pending {name}"),
        None if selected => format!("pending #{}", position + 1),
        None => return None,
    };
    let initializer = || {
        let block = exit.parent()?.parent()?;
        let branch = block.parent()?;
        if branch.kind() == "if_statement"
            && branch.child_by_field_name("consequence") == Some(block)
        {
            return branch.child_by_field_name("initializer");
        }
        None
    };
    if let Some(list) = exit
        .named_children(&mut exit.walk())
        .find(|child| child.kind() == "expression_list")
    {
        let mut walk = list.walk();
        let mut values = list
            .named_children(&mut walk)
            .filter(|n| n.kind() != "comment");
        let value = values.nth(position)?;
        if values.count() + position + 1 != count {
            return None;
        }
        if Some(&source[value.byte_range()]) != name {
            let raw = &source[value.byte_range()];
            if value.start_position().row == exit.start_position().row && !raw.contains('\n') {
                detail.push_str(" = ");
                detail.push_str(&super::abbreviated(raw));
            } else {
                detail.push_str(" =");
                super::source_lines(&mut detail, raw, line + value.start_position().row as u32);
            }
            if let Some(init) = initializer() {
                detail.push_str(" | init");
                super::source_lines(
                    &mut detail,
                    &source[init.byte_range()],
                    line + init.start_position().row as u32,
                );
            }
            return Some(detail);
        }
    }
    let name = name?;
    let assigns = |node: Node<'_>| {
        node.child_by_field_name("left").is_some_and(|left| {
            left.named_children(&mut left.walk())
                .any(|target| target.kind() == "identifier" && &source[target.byte_range()] == name)
        })
    };
    let mut previous = exit.prev_named_sibling().or_else(initializer);
    // Quote a conditional rewrite together with its guard. An initializer or a
    // short declaration in the branch could instead introduce a different name.
    let mut rewrite = None;
    if let Some(branch) = previous
        && branch.kind() == "if_statement"
        && branch.child_by_field_name("initializer").is_none()
        && branch.child_by_field_name("alternative").is_none()
        && let Some(list) = branch.child_by_field_name("consequence")?.named_child(0)
        && list.kind() == "statement_list"
        && list.named_child_count() == 1
        && let Some(write) = list.named_child(0)
        && write.kind() == "assignment_statement"
        && assigns(write)
    {
        rewrite = Some(branch);
        previous = branch.prev_named_sibling();
    }
    if let Some(write) = previous
        && matches!(
            write.kind(),
            "assignment_statement" | "short_var_declaration"
        )
        && assigns(write)
    {
        super::source_lines(
            &mut detail,
            &source[write.byte_range()],
            line + write.start_position().row as u32,
        );
    }
    if let Some(branch) = rewrite {
        super::source_lines(
            &mut detail,
            &source[branch.byte_range()],
            line + branch.start_position().row as u32,
        );
    }
    Some(detail)
}

// Conditional on reaching this return in this frame. A preceding sibling of
// the return or its ancestor has already executed, even in a loop iteration.
fn registration_at<'t>(
    call: Node<'t>,
    exit: Node<'t>,
    jumps: &[usize],
) -> (&'static str, Option<Node<'t>>) {
    let before = call.start_byte() < exit.start_byte();
    // A block ending in return cannot carry this registration past the
    // block or into a later iteration unless a branch escapes it first.
    if let Some(list) = call.parent()
        && list.kind() == "statement_list"
        && (exit.start_byte() >= list.end_byte()
            || (!before
                && list.byte_range().contains(&exit.start_byte())
                && std::iter::successors(list.parent(), Node::parent)
                    .any(|p| p.kind() == "for_statement")))
        && let Some(last) = list.named_child(list.named_child_count().saturating_sub(1) as u32)
        && last.kind() == "return_statement"
        && jumps
            .get(jumps.partition_point(|&b| b < call.end_byte()))
            .is_none_or(|&b| b >= list.end_byte())
    {
        return ("skipped", Some(last));
    }
    let mut branch = call;
    while let Some(parent) = branch.parent() {
        if parent.byte_range().contains(&exit.start_byte()) {
            if before && branch == call && parent.kind() == "statement_list" {
                return ("registered", None);
            }
            // A previous iteration may have registered even a later site or
            // one in a mutually exclusive arm.
            if std::iter::successors(Some(parent), Node::parent)
                .any(|p| p.kind() == "for_statement")
            {
                return ("unknown", None);
            }
            if !before
                || matches!(
                    parent.kind(),
                    "if_statement"
                        | "expression_switch_statement"
                        | "type_switch_statement"
                        | "select_statement"
                )
            {
                return ("skipped", None);
            }
            return ("unknown", None);
        }
        branch = parent;
    }
    ("unknown", None)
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
