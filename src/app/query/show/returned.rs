//! Source events for a returned Python name, not a path through the events.
//! Quote the actual binding or call so a child write cannot look like a rebind.

use super::{Index, Node as Subject, Value, Writer};
use crate::domain::{facts::SymKind, filetype::FileType};
use crate::extract::lang;
use tree_sitter::{Node, Parser};

const LIMIT: usize = 128;

pub(super) fn write(index: &Index, writer: &mut Writer, node: u32) {
    let Subject::Symbol(symbol) = index.node(node) else {
        return;
    };
    if !matches!(symbol.kind(), SymKind::Fn | SymKind::Method)
        || index.file_of(node).file_type() != Some(FileType::Python)
        || writer.is_full()
    {
        return;
    }
    let path = index.path_of(node);
    let Some(source) = writer.source(path) else {
        return;
    };
    let Some((byte, detail)) = events(
        source,
        path,
        index.string(symbol.name),
        symbol.line,
        symbol.end_line,
    ) else {
        return;
    };
    writer.location_line(
        "value",
        path,
        symbol.line,
        &format!("+{byte} {detail}"),
        &[
            ("t", Value::Str("value")),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(symbol.line))),
            ("byte", Value::Int(byte as u64)),
            ("expression", Value::Str(&detail)),
            ("conf", Value::Str("exact")),
        ],
    );
}

fn events(source: &str, path: &str, name: &str, line: u32, end: u32) -> Option<(usize, String)> {
    let row = line.checked_sub(1)? as usize;
    let mut starts =
        std::iter::once(0).chain(memchr::memchr_iter(b'\n', source.as_bytes()).map(|at| at + 1));
    let offset = starts.nth(row)?;
    let stop = starts
        .nth(end.checked_sub(line)? as usize)
        .unwrap_or(source.len());
    let body = source.get(offset..stop)?;
    if body.len() > 32768 || !body.contains("return ") || body.contains('\u{fffd}') {
        return None;
    }
    let code = body.trim_start_matches([' ', '\t']);
    let start = stop - code.len();
    let (_, grammar, _) = lang::lookup(FileType::Python, path)?;
    let mut parser = Parser::new();
    parser.set_language(&grammar).ok()?;
    let tree = parser.parse(code, None)?;
    let root = tree.root_node();
    let source = code;
    let function = root.named_child(0)?;
    if function.kind() != "function_definition"
        || function.has_error()
        || &source[function.child_by_field_name("name")?.byte_range()] != name
    {
        return None;
    }
    let mut statements = Vec::new();
    collect(function.child_by_field_name("body")?, 0, &mut statements)?;
    let mut returned = None;
    for site in &statements {
        if site.kind() != "return_statement" {
            continue;
        }
        let result = site.named_child(0)?;
        if result.kind() != "identifier" || site.named_child_count() != 1 {
            return None;
        }
        let word = &source[result.byte_range()];
        if returned.replace(word).is_some_and(|prior| prior != word) {
            return None;
        }
    }
    let word = returned?;
    let mut details = String::new();
    let mut interesting = false;
    for site in statements {
        let expr = site.named_child(0)?;
        let exit = matches!(site.kind(), "return_statement" | "raise_statement");
        let target = expr
            .child_by_field_name("left")
            .filter(|_| matches!(expr.kind(), "assignment" | "augmented_assignment"));
        let binds = target.is_some_and(|t| &source[t.byte_range()] == word);
        let child = target.is_some_and(|t| projection(t, source, word));
        let rhs = if target.is_some() {
            expr.child_by_field_name("right")?
        } else {
            expr
        };
        let call = if rhs.kind() == "await" {
            rhs.named_child(0)?
        } else {
            rhs
        };
        let passes = call.kind() == "call" && argument(call, source, word);
        let receiver = call.kind() == "call"
            && call
                .child_by_field_name("function")
                .is_some_and(|t| projection(t, source, word));
        if !(exit || binds || child || passes || receiver) {
            continue;
        }
        interesting |= child
            || passes
            || (binds && rhs.kind() == "await" && &source[call.byte_range()] == word);
        let text = source.get(site.byte_range())?;
        if text.len() > 192 || text.contains(['\r', '\n']) && text.contains(['#', '\'', '"', '\\'])
        {
            // A long error message is irrelevant to the exit. Never rewrite a literal.
            if site.kind() != "raise_statement" || passes || expr.kind() != "call" {
                return None;
            }
            let error = expr.child_by_field_name("function")?;
            if error.kind() != "identifier" {
                return None;
            }
            append(
                &mut details,
                site,
                source,
                (row, start),
                &format!("raise {}(...)", &source[error.byte_range()]),
            )?;
        } else {
            append(
                &mut details,
                site,
                source,
                (row, start),
                &text.lines().map(str::trim).collect::<Vec<_>>().join(" "),
            )?;
        }
        if details.len() > 1024 {
            return None;
        }
    }
    interesting.then(|| (start, format!("sites {word}{details}")))
}

fn projection(mut target: Node<'_>, source: &str, word: &str) -> bool {
    for _ in 0..6 {
        let base = match target.kind() {
            "attribute" => "object",
            "subscript" => "value",
            _ => return false,
        };
        let Some(node) = target.child_by_field_name(base) else {
            return false;
        };
        if node.kind() == "identifier" {
            return &source[node.byte_range()] == word;
        }
        target = node;
    }
    false
}

fn argument(call: Node<'_>, source: &str, word: &str) -> bool {
    let Some(args) = call.child_by_field_name("arguments") else {
        return false;
    };
    (0..args.named_child_count() as u32)
        .filter_map(|i| args.named_child(i))
        .any(|a| {
            let value = a.child_by_field_name("value").unwrap_or(a);
            value.kind() == "identifier" && &source[value.byte_range()] == word
        })
}

// Traverse statement containers only. Never enter a comprehension or nested callable.
fn collect<'a>(node: Node<'a>, depth: usize, out: &mut Vec<Node<'a>>) -> Option<()> {
    if depth > 16 || node.named_child_count() > LIMIT {
        return None;
    }
    for i in 0..node.named_child_count() as u32 {
        let child = node.named_child(i)?;
        match child.kind() {
            "block" | "if_statement" | "elif_clause" | "else_clause" | "with_statement"
            | "for_statement" | "while_statement" | "try_statement" | "except_clause"
            | "finally_clause" => collect(child, depth + 1, out)?,
            "return_statement" | "raise_statement" | "expression_statement" => out.push(child),
            "match_statement" => return None,
            _ => {}
        }
        if out.len() > LIMIT {
            return None;
        }
    }
    Some(())
}

fn append(
    detail: &mut String,
    site: Node<'_>,
    source: &str,
    (row, start): (usize, usize),
    text: &str,
) -> Option<()> {
    let mut parent = site.parent()?;
    let mut guards = Vec::new();
    while parent.kind() != "function_definition" {
        if parent.kind() == "block" {
            let outer = parent.parent()?;
            if outer.kind() != "function_definition" {
                let header = source
                    .get(outer.start_byte()..parent.start_byte())?
                    .trim_end();
                if header.len() > 100 || header.chars().any(char::is_control) {
                    return None;
                }
                if outer.kind() == "else_clause" && outer.parent()?.kind() == "if_statement" {
                    let branch = outer.parent()?;
                    let condition = branch.child_by_field_name("condition")?;
                    let test = source.get(condition.byte_range())?;
                    if test.len() > 100
                        || test.chars().any(char::is_control)
                        || branch.named_child_count() != 3
                    {
                        return None;
                    }
                    guards.push(std::borrow::Cow::Owned(format!("unless {test}:")));
                } else {
                    guards.push(std::borrow::Cow::Borrowed(header));
                }
            }
        }
        parent = parent.parent()?;
    }
    detail.push_str(&format!(
        " :{}+{} ",
        row + site.start_position().row + 1,
        start + site.start_byte()
    ));
    for guard in guards.into_iter().rev() {
        detail.push_str(&guard);
        detail.push(' ');
    }
    detail.push_str(text);
    Some(())
}
