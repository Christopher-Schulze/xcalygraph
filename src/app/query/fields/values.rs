//! Assignment evidence for one requested field. An argument at a call is
//! not evidence that the callee returns that argument.

use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::{Node, Parser};

use super::super::local::{contains_node, refusal};
use super::super::show::snippet;
use super::{Filter, Index, Source};
use crate::app::query::output::{Value, Writer};
use crate::domain::filetype::FileType;
use crate::domain::graph::{Confidence, EdgeKind};
use crate::extract::lang;

mod slots;

const STEPS: usize = 6;
const WIDTH: usize = 160;

pub(super) struct FieldSite<'a> {
    pub owner: &'a str,
    pub writer: Option<u32>,
}

pub(super) struct Transition<'a> {
    pub path: &'a str,
    pub line: u32,
    pub byte: usize,
    pub context: String,
}

pub(super) fn write<'a>(
    writer: &mut Writer,
    index: &'a Index,
    filter: &Filter,
    file: &Source,
    field: &str,
    lines: &BTreeMap<u32, FieldSite<'_>>,
    transitions: &mut Vec<Transition<'a>>,
) {
    let record = &index.derived.files()[file.file as usize];
    let Some(language) = record.file_type() else {
        return;
    };
    let path = index.string(record.path);
    let source = file.text.as_str();
    if !matches!(
        language,
        FileType::Python | FileType::TypeScript | FileType::JavaScript
    ) {
        return;
    }
    if !lines.values().any(|s| s.writer.is_some()) {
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
    let calls = if language == FileType::Python {
        local_calls(index, filter, lines, root)
    } else {
        BTreeMap::new()
    };
    let mut starts =
        std::iter::once(0).chain(memchr::memchr_iter(b'\n', source.as_bytes()).map(|i| i + 1));
    let mut previous = 0;
    let mut flags = BTreeMap::<(usize, bool), Vec<(u32, usize)>>::new();
    let mut guards = Vec::new();
    for (&line, site) in lines {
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
            if site.writer.is_none() {
                if let Some(guard) = boolean_guard(name, site.owner, source) {
                    guards.push((line, at, guard));
                }
                continue;
            }
            let Some(evidence) = assignment(name, source, site.owner, &calls) else {
                continue;
            };
            if let Some(key) = evidence.flag {
                flags.entry(key).or_default().push((line, at));
            }
            if let Some(context) = evidence.transition {
                transitions.push(Transition {
                    path,
                    line,
                    byte: at,
                    context,
                });
            }
            let Some(detail) = evidence.value else {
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
    for (line, byte, (class, expected, exit)) in guards {
        let Some(writes) = flags.get(&(class, expected)) else {
            continue;
        };
        let mut context = String::from(if expected { "True" } else { "False" });
        for (at, offset) in writes {
            context.push_str(&format!(" :{at}+{offset}"));
        }
        context.push_str(&format!(
            " -> :{} {}",
            exit.start_position().row + 1,
            snippet(exit, source)
        ));
        transitions.push(Transition {
            path,
            line,
            byte,
            context,
        });
    }
}

fn method_class(method: Node<'_>, source: &str, owner: &str) -> Option<usize> {
    let mut declaration = method;
    if method.parent()?.kind() == "decorated_definition" {
        declaration = method.parent()?;
    }
    let class = declaration.parent()?.parent()?;
    (matches!(class.kind(), "class_definition" | "class_declaration")
        && &source[class.child_by_field_name("name")?.byte_range()] == owner)
        .then_some(class.start_byte())
}

// Match the spelling and polarity of a direct field test. Another method
// may overwrite it, so never claim a particular invocation reaches the exit.
fn boolean_guard<'t>(name: Node<'t>, owner: &str, source: &str) -> Option<(usize, bool, Node<'t>)> {
    let field = name.parent()?;
    if field.kind() != "attribute"
        || field.child_by_field_name("attribute")? != name
        || &source[field.child_by_field_name("object")?.byte_range()] != "self"
    {
        return None;
    }
    let negated = field.parent()?.kind() == "not_operator";
    let test = if negated { field.parent()? } else { field };
    let branch = test.parent()?;
    if branch.child_by_field_name("condition")? != test {
        return None;
    }
    let exit = refusal(branch)?;
    let method = branch.parent()?.parent()?;
    if method.kind() != "function_definition" || method.has_error() {
        return None;
    }
    Some((method_class(method, source, owner)?, !negated, exit))
}

struct Assignment {
    flag: Option<(usize, bool)>,
    value: Option<String>,
    transition: Option<String>,
}

fn assignment(
    name: Node<'_>,
    source: &str,
    owner: &str,
    calls: &BTreeMap<usize, Helper<'_>>,
) -> Option<Assignment> {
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
    let target = expression(member, source)?;
    let rhs = expression(value, source);
    let mut detail = format!("{target} = {}", rhs.unwrap_or_default());
    let mut guard = None;
    let mut complete = rhs.is_some();
    let mut current = write;
    let mut depth = 0;
    while let Some(parent) = current.parent() {
        depth += 1;
        if depth > 32 {
            return None;
        }
        match parent.kind() {
            "if_statement" | "elif_clause" => {
                let condition = parent.child_by_field_name("condition")?;
                if current.kind() == "elif_clause" {
                    current = parent;
                    continue;
                }
                if parent.kind() == "elif_clause" {
                    complete = false;
                }
                let when = if parent.child_by_field_name("consequence") == Some(current) {
                    if parent.kind() == "elif_clause" {
                        "elif"
                    } else {
                        "if"
                    }
                } else if parent.child_by_field_name("alternative") == Some(current) {
                    "unless"
                } else {
                    return None;
                };
                if let Some(test) = expression(condition, source) {
                    detail.push_str(&format!(" {when} {test}"));
                    if guard.is_none()
                        && member.kind() == "attribute"
                        && tests_field(condition, target, source)
                    {
                        guard = Some((when, condition.start_position().row + 1, test));
                    }
                } else {
                    complete = false;
                }
            }
            "function_definition" | "method_definition" => {
                let class = method_class(parent, source, owner)?;
                let params = parent.child_by_field_name("parameters")?;
                if parent.has_error() {
                    return None;
                }
                let transition = if parent.kind() == "function_definition" {
                    state_change(
                        write.parent()?,
                        target,
                        source,
                        guard,
                        (!complete).then_some(value),
                    )
                } else {
                    None
                };
                return Some(Assignment {
                    flag: match rhs {
                        Some("True") => Some((class, true)),
                        Some("False") => Some((class, false)),
                        _ => None,
                    },
                    value: complete.then(|| inputs(value, params, source, detail, calls)),
                    transition,
                });
            }
            "expression_statement" | "statement_block" | "block" | "else_clause" => {}
            _ => return None,
        }
        current = parent;
    }
    None
}

fn tests_field(condition: Node<'_>, target: &str, source: &str) -> bool {
    contains_node(condition, |n| {
        n.kind() == "attribute" && &source[n.byte_range()] == target
    }) == Some(true)
}

// Add only evidence absent from the value line. Both share the field byte.
fn state_change(
    statement: Node<'_>,
    target: &str,
    source: &str,
    guard: Option<(&str, usize, &str)>,
    missing_value: Option<Node<'_>>,
) -> Option<String> {
    let exit = preceding_exit(statement, target, source);
    if exit.is_none() && guard.is_none() {
        return None;
    }
    let next = following_call(statement, source);
    let mut context = if let Some(exit) = exit {
        exit
    } else {
        let (when, line, test) = guard?;
        if missing_value.is_some() {
            format!("{when} :{line} {test}")
        } else if next.is_some() {
            format!("{when} :{line}")
        } else {
            return None;
        }
    };
    if let Some(mut operand) = missing_value {
        while operand.kind() == "parenthesized_expression" && operand.named_child_count() == 1 {
            operand = operand.named_child(0)?;
        }
        context = format!("{target} = {} | {context}", snippet(operand, source));
    }
    if let Some(next) = next {
        context.push_str(&next);
    }
    Some(context)
}

// Only sibling syntax. Neither the write nor the following call is guaranteed.
fn preceding_exit(statement: Node<'_>, target: &str, source: &str) -> Option<String> {
    let branch = std::iter::successors(statement.prev_named_sibling(), Node::prev_named_sibling)
        .find(|n| n.kind() != "comment")?;
    if branch.kind() != "if_statement" || branch.child_by_field_name("alternative").is_some() {
        return None;
    }
    let condition = branch.child_by_field_name("condition")?;
    if !tests_field(condition, target, source) {
        return None;
    }
    let body = branch.child_by_field_name("consequence")?;
    let exit = body
        .named_children(&mut body.walk())
        .filter(|n| n.kind() != "comment")
        .last()?;
    let action = match exit.kind() {
        "return_statement" => "return",
        "raise_statement" => "raise",
        _ => return None,
    };
    Some(format!(
        "if :{} {} -> :{} {action}",
        branch.start_position().row + 1,
        expression(condition, source)?,
        exit.start_position().row + 1
    ))
}

fn following_call(statement: Node<'_>, source: &str) -> Option<String> {
    let mut next = std::iter::successors(statement.next_named_sibling(), Node::next_named_sibling)
        .find(|n| n.kind() != "comment")?;
    let mut context = String::new();
    if next.kind() == "with_statement" {
        let kind = if next.child(0)?.kind() == "async" {
            "async with"
        } else {
            "with"
        };
        context = format!(" :{} {kind}", next.start_position().row + 1);
        let body = next.child_by_field_name("body")?;
        next = body
            .named_children(&mut body.walk())
            .find(|n| n.kind() != "comment")?;
    }
    if next.kind() != "expression_statement" || next.named_child_count() != 1 {
        return None;
    }
    let expr = next.named_child(0)?;
    let call = if expr.kind() == "await" {
        expr.named_child(0)?
    } else {
        expr
    };
    if call.kind() != "call" {
        return None;
    }
    Some(format!(
        " | next{context} :{} {}",
        expr.start_position().row + 1,
        snippet(expr, source)
    ))
}

fn inputs<'t>(
    mut value: Node<'t>,
    params: Node<'t>,
    source: &str,
    mut detail: String,
    calls: &BTreeMap<usize, Helper<'_>>,
) -> String {
    for _ in 0..STEPS {
        if let Some((result, selected)) = returned(value, source, calls) {
            detail.push_str(&result);
            let Some(actual) = selected else {
                return detail;
            };
            value = actual;
        }
        if let Some(writes) = slots::evidence(value, source, params, calls) {
            detail.push_str(&writes);
            return detail;
        }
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
        match binding(input, params, word, source, calls) {
            Some(Binding::Write(site, rhs)) => {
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
            Some(Binding::Param(site)) => {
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
            Some(Binding::Branch(branch)) => {
                detail.push_str(&format!(" <- ?{word}"));
                if let Some(arms) = alternatives(branch, params, word, source, calls) {
                    detail.push_str(&arms);
                }
                return detail;
            }
            Some(Binding::Passed(site)) => {
                detail.push_str(&format!(
                    " <- ?{word} :{} discarded {}",
                    site.start_position().row + 1,
                    expression(site, source).unwrap_or("?")
                ));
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

struct Helper<'t> {
    definition: Node<'t>,
    cut: bool,
}

/// Check membership of the selected helper in a nontrivial call cycle.
/// Only its own file matters. Exhausting the work bound also stops the trace.
fn cycle_or_limit(index: &Index, root: u32) -> bool {
    let mut pending = vec![root];
    let mut seen = BTreeSet::from([root]);
    let mut budget = 128usize;
    while let Some(node) = pending.pop() {
        for edge in index.derived.outgoing(node) {
            if budget == 0 {
                return true;
            }
            budget -= 1;
            if edge.kind() != EdgeKind::Calls
                || !edge.is_exact()
                || index.file_index_of(edge.node) != index.file_index_of(root)
            {
                continue;
            }
            if edge.node == root {
                return true;
            }
            if seen.insert(edge.node) {
                pending.push(edge.node);
            }
        }
    }
    false
}

/// Keep exact call occurrences distinct even for several calls on one line.
/// A competing target at the same byte invalidates the association.
fn local_calls<'t>(
    index: &Index,
    filter: &Filter,
    lines: &BTreeMap<u32, FieldSite<'_>>,
    root: Node<'t>,
) -> BTreeMap<usize, Helper<'t>> {
    let mut targets = BTreeMap::new();
    let callers: BTreeSet<_> = lines.values().filter_map(|s| s.writer).collect();
    for caller in callers {
        for edge in index.derived.outgoing(caller) {
            if edge.kind() != EdgeKind::Calls {
                continue;
            }
            index
                .derived
                .visit_occurrences(caller, edge.node, edge, |site| {
                    if site.byte == crate::domain::facts::NO_BYTE {
                        return;
                    }
                    let target = (site.confidence == Confidence::Exact
                        && index.file_index_of(site.target) == index.file_index_of(caller)
                        && filter.includes(index, site.target))
                    .then_some(site.target);
                    targets
                        .entry(site.byte as usize)
                        .and_modify(|prior| {
                            if *prior != target {
                                *prior = None;
                            }
                        })
                        .or_insert(target);
                });
        }
    }
    if targets.is_empty() {
        return BTreeMap::new();
    }
    let mut cursor = root.walk();
    let definitions: BTreeMap<_, _> = root
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "function_definition" && !node.has_error())
        .map(|node| (node.start_position().row as u32 + 1, node))
        .collect();
    let mut cuts = BTreeMap::new();
    targets
        .into_iter()
        .filter_map(|(byte, target)| {
            let id = target?;
            let definition = *definitions.get(&index.line_of(id))?;
            let cut = *cuts.entry(id).or_insert_with(|| cycle_or_limit(index, id));
            Some((byte, Helper { definition, cut }))
        })
        .collect()
}

/// Only an unconditional, unmodified return can bind a slot directly.
struct ReturnSite<'t, 'd> {
    result: Node<'d>,
    params: Node<'d>,
    args: Node<'t>,
    projection: Option<u32>,
    choices: Option<String>,
    function: Node<'t>,
    cut: bool,
}

fn guarded_returns(branch: Node<'_>, source: &str) -> Option<String> {
    let mut choices = String::new();
    let mut cursor = branch.walk();
    for arm in
        std::iter::once(branch).chain(branch.children_by_field_name("alternative", &mut cursor))
    {
        let condition = arm.child_by_field_name("condition")?;
        let body = arm.child_by_field_name("consequence")?;
        if may_bind(condition) || body.named_child_count() != 1 || choices.len() > 320 {
            return None;
        }
        let exit = body.named_child(0)?;
        let line = exit.start_position().row + 1;
        let value = match exit.kind() {
            "raise_statement" => format!(":{line} raise"),
            "return_statement" if exit.named_child_count() == 1 => {
                let result = exit.named_child(0)?;
                if may_bind(result) {
                    return None;
                }
                format!(
                    ":{line}+{} {}",
                    result.start_byte(),
                    expression(result, source)?
                )
            }
            _ => return None,
        };
        choices.push_str(&format!(
            "if :{} {} then {value} else ",
            condition.start_position().row + 1,
            expression(condition, source)?
        ));
    }
    Some(choices)
}

fn return_site<'t, 'd>(
    value: Node<'t>,
    source: &str,
    calls: &BTreeMap<usize, Helper<'d>>,
) -> Option<ReturnSite<'t, 'd>> {
    let (call, projection) = if value.kind() == "subscript" && value.named_child_count() == 2 {
        let index = value.child_by_field_name("subscript")?;
        if index.kind() != "integer" {
            return None;
        }
        (
            value.child_by_field_name("value")?,
            Some(source[index.byte_range()].parse::<u32>().ok()?),
        )
    } else {
        (value, None)
    };
    if call.kind() != "call" {
        return None;
    }
    let function = call.child_by_field_name("function")?;
    let helper = calls.get(&function.start_byte())?;
    let definition = helper.definition;
    if function.kind() != "identifier"
        || definition.child(0)?.kind() != "def"
        || source[definition.child_by_field_name("name")?.byte_range()]
            != source[function.byte_range()]
    {
        return None;
    }
    let body = definition.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let mut statements = body.named_children(&mut cursor).filter(|n| !n.is_extra());
    let mut statement = statements.next()?;
    if statement.kind() == "expression_statement"
        && statement.named_child(0)?.kind() == "string"
        && source[statement.byte_range()].starts_with(['\'', '"'])
    {
        statement = statements.next()?;
    }
    let choices = if statement.kind() == "return_statement" {
        None
    } else {
        if projection.is_some() {
            return None;
        }
        let mut prefix = String::new();
        if let Some((target, rhs)) = assigned(statement) {
            if target.kind() != "identifier" || may_bind(rhs) {
                return None;
            }
            prefix = format!(
                ":{} {} ",
                statement.start_position().row + 1,
                expression(statement, source)?
            );
            statement = statements.next()?;
        }
        if statement.kind() != "if_statement" {
            return None;
        }
        prefix.push_str(&guarded_returns(statement, source)?);
        statement = statements.next()?;
        Some(prefix)
    };
    if statement.kind() != "return_statement"
        || statements.next().is_some()
        || statement.named_child_count() != 1
    {
        return None;
    }
    let mut result = statement.named_child(0)?;
    if let Some(slot) = projection {
        if !matches!(result.kind(), "tuple" | "expression_list")
            || result
                .named_children(&mut result.walk())
                .any(|n| n.is_extra() || n.kind() == "list_splat")
        {
            return None;
        }
        result = result.named_child(slot)?;
    }
    let params = definition.child_by_field_name("parameters")?;
    let args = call.child_by_field_name("arguments")?;
    if params.named_child_count() != args.named_child_count() || params.named_child_count() > 8 {
        return None;
    }
    Some(ReturnSite {
        result,
        params,
        args,
        projection,
        choices,
        function,
        cut: helper.cut,
    })
}

/// Attribute labels, keyword names and nested bindings are not reads of a
/// formal. Only the first iterable of a comprehension is in the outer scope.
fn reads_formal(mut node: Node<'_>, result: Node<'_>, source: &str, formal: &str) -> bool {
    if node.kind() != "identifier" || &source[node.byte_range()] != formal {
        return false;
    }
    while node != result {
        let Some(parent) = node.parent() else {
            return false;
        };
        match parent.kind() {
            "attribute" if parent.child_by_field_name("attribute") == Some(node) => return false,
            "keyword_argument" if parent.child_by_field_name("name") == Some(node) => return false,
            "lambda" | "named_expression" => return false,
            "for_in_clause" if parent.child_by_field_name("right") != Some(node) => return false,
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression"
                if node.kind() != "for_in_clause" || parent.named_child(1) != Some(node) =>
            {
                return false;
            }
            _ => {}
        }
        node = parent;
    }
    true
}

fn returned<'t>(
    value: Node<'t>,
    source: &str,
    calls: &BTreeMap<usize, Helper<'_>>,
) -> Option<(String, Option<Node<'t>>)> {
    let ReturnSite {
        result,
        params,
        args,
        projection,
        choices,
        function,
        cut,
    } = return_site(value, source, calls)?;
    let recursive = cut
        || contains_node(result, |node| {
            node.kind() == "call"
                && node.child_by_field_name("function").is_some_and(|callee| {
                    source[callee.byte_range()] == source[function.byte_range()]
                })
        }) != Some(false);
    let mut mapping = Vec::new();
    let mut direct = None;
    let mut operand = None;
    for i in 0..params.named_child_count() as u32 {
        let mut param = params.named_child(i)?;
        if param.kind() == "typed_parameter" {
            param = param.named_child(0)?;
        }
        let arg = args.named_child(i)?;
        if param.kind() != "identifier"
            || arg.is_extra()
            || matches!(
                arg.kind(),
                "keyword_argument" | "list_splat" | "dictionary_splat"
            )
        {
            return None;
        }
        let formal = expression(param, source)?;
        let actual = expression(arg, source)?;
        if !recursive
            && choices.is_none()
            && result.kind() == "identifier"
            && &source[result.byte_range()] == formal
        {
            direct = Some((format!(" arg{}={actual}", i + 1), arg));
        } else if choices.is_none()
            && !recursive
            && args.named_child_count() == 1
            && contains_node(result, |node| reads_formal(node, result, source, formal))
                == Some(true)
        {
            operand = Some(arg);
        }
        mapping.push(format!("{formal}={actual}"));
    }
    if let Some(choices) = choices {
        return Some((
            format!(
                " <- ? {choices}:{}+{} {} inputs({})",
                result.start_position().row + 1,
                result.start_byte(),
                expression(result, source)?,
                mapping.join(", ")
            ),
            args.named_child(0)
                .filter(|_| args.named_child_count() == 1 && !recursive),
        ));
    }
    let (mut slots, selected) = match direct {
        Some((label, actual)) => (label, Some(actual)),
        None => (format!(" inputs({})", mapping.join(", ")), operand),
    };
    if recursive {
        slots.push_str(" <- ?");
    }
    let selection = projection.map(|i| format!("[{i}]")).unwrap_or_default();
    Some((
        format!(
            " <- :{}+{} return{selection} {}{slots}",
            result.start_position().row + 1,
            result.start_byte(),
            expression(result, source)?
        ),
        selected,
    ))
}

fn may_bind(node: Node<'_>) -> bool {
    contains_node(node, |n| {
        matches!(
            n.kind(),
            "named_expression"
                | "assignment"
                | "assignment_expression"
                | "augmented_assignment"
                | "augmented_assignment_expression"
                | "update_expression"
        )
    }) != Some(false)
}

fn expression<'s>(node: Node<'_>, source: &'s str) -> Option<&'s str> {
    let text = source.get(node.byte_range())?;
    (text.len() <= WIDTH && !text.chars().any(char::is_control)).then_some(text)
}

fn literal_base(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() != "subscript" || node.named_child_count() != 2 {
        return None;
    }
    let key = node.child_by_field_name("subscript")?;
    if key.kind() != "integer"
        && (key.kind() != "string"
            || contains_node(key, |n| n.kind() == "interpolation") != Some(false))
    {
        return None;
    }
    node.child_by_field_name("value")
}

/// Follow a single operand only. The printed expression preserves the distinction
/// between a call receiver, an argument and the result assigned to the field.
fn operand(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..STEPS {
        node = match node.kind() {
            "identifier" => return Some(node),
            "attribute" | "member_expression" => node.child_by_field_name("object")?,
            "subscript" => literal_base(node)?,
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

fn exit_test(branch: Node<'_>, source: &str) -> Option<String> {
    if branch.kind() != "if_statement" || branch.child_by_field_name("alternative").is_some() {
        return None;
    }
    let body = branch.child_by_field_name("consequence")?;
    if body.named_child_count() != 1
        || !matches!(
            body.named_child(0)?.kind(),
            "raise_statement" | "throw_statement" | "return_statement"
        )
    {
        return None;
    }
    let condition = branch.child_by_field_name("condition")?;
    let test = expression(condition, source)?;
    if may_bind(condition) {
        return None;
    }
    Some(format!(
        " unless :{} {test},",
        branch.start_position().row + 1
    ))
}

fn nested_choice(branch: Node<'_>, word: &str, source: &str) -> Option<String> {
    let mut parts = String::new();
    let mut cursor = branch.walk();
    let choices =
        std::iter::once(branch).chain(branch.children_by_field_name("alternative", &mut cursor));
    for part in choices.take(4) {
        if part.kind() == "else_clause" {
            let other = arm(part.child_by_field_name("body")?, word, source)?;
            return Some(format!("({parts}{other})"));
        }
        let condition = part.child_by_field_name("condition")?;
        let guard = expression(condition, source)?;
        if may_bind(condition) {
            return None;
        }
        let yes = arm(part.child_by_field_name("consequence")?, word, source)?;
        parts.push_str(&format!(
            "if :{} {guard} then {yes} else ",
            condition.start_position().row + 1
        ));
    }
    None
}

/// Distinct reaching definitions for one simple join. A second independent join,
/// loop, shadow or unmodelled statement leaves the original unknown intact.
fn alternatives(
    branch: Node<'_>,
    params: Node<'_>,
    word: &str,
    source: &str,
    calls: &BTreeMap<usize, Helper<'_>>,
) -> Option<String> {
    let mut branch = branch;
    let mut exits = String::new();
    for _ in 0..2 {
        let Some(test) = exit_test(branch, source) else {
            break;
        };
        exits.push_str(&test);
        let Binding::Branch(prev) = binding(branch, params, word, source, calls)? else {
            return None;
        };
        branch = prev;
    }
    let condition = branch.child_by_field_name("condition")?;
    let guard = expression(condition, source)?;
    if may_bind(condition) {
        return None;
    }
    let block = branch.child_by_field_name("consequence")?;
    let yes = if block.named_child_count() == 1 && block.named_child(0)?.kind() == "if_statement" {
        nested_choice(block.named_child(0)?, word, source)?
    } else {
        arm(block, word, source)?
    };
    let mut before = branch;
    if let Some(prev) = branch.prev_named_sibling()
        && let Some(test) = exit_test(prev, source)
    {
        exits.push_str(&test);
        before = prev;
    }
    let no = if let Some(other) = branch.child_by_field_name("alternative") {
        if other.kind() != "else_clause" {
            return None;
        }
        arm(other.named_child(0)?, word, source)?
    } else {
        match binding(before, params, word, source, calls)? {
            Binding::Param(site) => format!(":{} param {word}", site.start_position().row + 1),
            Binding::Write(site, rhs) => format!(
                ":{} {}",
                site.start_position().row + 1,
                expression(rhs, source)?
            ),
            Binding::Branch(_) | Binding::Passed(_) => return None,
        }
    };
    Some(format!(
        "{exits} if :{} {guard} then {yes} else {no}",
        condition.start_position().row + 1
    ))
}

fn arm(block: Node<'_>, word: &str, source: &str) -> Option<String> {
    if !matches!(block.kind(), "block" | "statement_block") || block.named_child_count() > 16 {
        return None;
    }
    let mut cursor = block.walk();
    let mut last = None;
    for stmt in block.named_children(&mut cursor).filter(|n| !n.is_extra()) {
        if stmt.kind() != "expression_statement" || stmt.named_child_count() != 1 {
            return None;
        }
        let assign = stmt.named_child(0)?;
        if !matches!(assign.kind(), "assignment" | "assignment_expression") {
            return None;
        }
        let target = assign.child_by_field_name("left")?;
        let rhs = assign.child_by_field_name("right")?;
        if target.kind() == "pattern_list" && rhs.kind() == "identifier" {
            let mut cursor = target.walk();
            for (slot, part) in target.named_children(&mut cursor).enumerate() {
                if part.kind() != "identifier" {
                    return None;
                }
                if &source[part.byte_range()] == word {
                    last = Some(format!(
                        ":{} unpack {}[{slot}]",
                        part.start_position().row + 1,
                        expression(rhs, source)?
                    ));
                }
            }
            continue;
        }
        if target.kind() != "identifier" {
            return None;
        }
        if may_bind(rhs) {
            return None;
        }
        if &source[target.byte_range()] == word {
            last = Some(format!(
                ":{} {}",
                target.start_position().row + 1,
                expression(rhs, source)?
            ));
        }
    }
    last
}

enum Binding<'t> {
    Param(Node<'t>),
    Write(Node<'t>, Node<'t>),
    Branch(Node<'t>),
    Passed(Node<'t>),
}

/// Stop at an earlier mention we cannot classify. In particular never jump
/// over a branch write, alias escape, shadowing declaration or update.
fn binding<'t>(
    input: Node<'t>,
    params: Node<'t>,
    word: &str,
    source: &str,
    calls: &BTreeMap<usize, Helper<'_>>,
) -> Option<Binding<'t>> {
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
            if prev.kind() == "if_statement" {
                return Some(Binding::Branch(prev));
            }
            if prev.kind() == "expression_statement"
                && prev.named_child_count() == 1
                && let Some(call) = prev.named_child(0)
                && matches!(call.kind(), "call" | "call_expression")
                && let Some(args) = call.child_by_field_name("arguments")
                && args
                    .named_children(&mut args.walk())
                    .any(|arg| arg.kind() == "identifier" && &source[arg.byte_range()] == word)
            {
                return Some(Binding::Passed(call));
            }
            let (target, rhs) = assigned(prev)?;
            // Storing a projection of the input in a sibling field is not
            // a new binding of the input. Stop at calls or computed targets.
            if matches!(target.kind(), "member_expression" | "attribute")
                && target
                    .child_by_field_name("object")
                    .is_some_and(|object| matches!(&source[object.byte_range()], "this" | "self"))
                && ((matches!(rhs.kind(), "member_expression" | "attribute")
                    && rhs
                        .child_by_field_name("object")
                        .is_some_and(|object| &source[object.byte_range()] == word))
                    || literal_base(rhs).is_some_and(|object| &source[object.byte_range()] == word)
                    || return_site(rhs, source, calls).is_some_and(|site| {
                        site.result.kind() == "identifier"
                            && !site.cut
                            && site.choices.is_none()
                            && site.projection.is_none()
                            && site
                                .args
                                .named_children(&mut site.args.walk())
                                .all(|arg| arg.kind() == "identifier")
                    }))
            {
                continue;
            }
            if target.kind() != "identifier" || &source[target.byte_range()] != word {
                return None;
            }
            return Some(Binding::Write(target, rhs));
        }
        if parent.kind() == "if_statement"
            && let Some(condition) = parent.child_by_field_name("condition")
            && may_bind(condition)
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
                    return Some(Binding::Param(id));
                }
            }
            break;
        }
    }
    None
}

fn assigned(statement: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if statement.named_child_count() != 1
        || !matches!(
            statement.kind(),
            "expression_statement" | "lexical_declaration" | "variable_declaration"
        )
    {
        return None;
    }
    let assign = statement.named_child(0)?;
    let (left, right) = match assign.kind() {
        "assignment" | "assignment_expression" => ("left", "right"),
        "variable_declarator" => ("name", "value"),
        _ => return None,
    };
    Some((
        assign.child_by_field_name(left)?,
        assign.child_by_field_name(right)?,
    ))
}
