//! Conditional definitions and literal signal operands. Shell state can
//! outlive a function or change inside a call, so only cite source order.

use super::super::show::snippet;
use tree_sitter::Node;

struct Trap<'a> {
    events: Vec<&'a str>,
    action: String,
    handler: Option<&'a str>,
}

fn trap<'a>(node: Node<'_>, source: &'a str) -> Option<Trap<'a>> {
    if node.kind() != "command"
        || node.has_error()
        || &source[node.child_by_field_name("name")?.byte_range()] != "trap"
    {
        return None;
    }
    let mut walk = node.walk();
    let mut args = node
        .children_by_field_name("argument", &mut walk)
        .peekable();
    let mut first = args.next()?;
    if &source[first.byte_range()] == "--" {
        first = args.next()?;
    }
    let raw = &source[first.byte_range()];
    let mut events = Vec::new();
    let unquoted = raw.trim_matches(['\'', '"']);
    let mut handler = None;
    let action = if args.peek().is_none() || unquoted == "0" {
        events.push(signal(raw)?);
        "reset".to_owned()
    } else {
        match raw {
            "-" | "'-'" | "\"-\"" => "reset".to_owned(),
            "''" | "\"\"" => "ignore".to_owned(),
            // Whether a leading number names an available signal depends
            // on the target shell. Do not confuse it with an action.
            _ if unquoted.starts_with('-') || unquoted.bytes().all(|b| b.is_ascii_digit()) => {
                return None;
            }
            _ => {
                let literal = first.kind() == "raw_string"
                    || (matches!(first.kind(), "word" | "string")
                        && !raw.contains(['$', '`', '\\', '*', '?', '[', '{', '~']));
                let mode = if literal { "set" } else { "action?" };
                handler = literal.then_some(unquoted);
                format!("{mode} {}", snippet(first, source))
            }
        }
    };
    for arg in args {
        events.push(signal(&source[arg.byte_range()])?);
    }
    Some(Trap {
        events,
        action,
        handler,
    })
}

fn signal(raw: &str) -> Option<&str> {
    let word = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(raw);
    if word.is_empty() || !word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some(if word == "0" { "EXIT" } else { word })
}

fn adjacent(mut node: Node<'_>, later: bool) -> Option<Node<'_>> {
    loop {
        node = if later {
            node.next_named_sibling()?
        } else {
            node.prev_named_sibling()?
        };
        if !node.is_extra() {
            return Some(node);
        }
    }
}

pub(super) fn command_site(node: Node<'_>, source: &str) -> Option<String> {
    let name = &source[node.child_by_field_name("name")?.byte_range()];
    if name != "trap" {
        return definition(node, source, name);
    }
    let current = trap(node, source)?;
    let mut detail = format!("trap {} {}", current.events.join(","), current.action);
    if let Some(action) = current.handler
        && let Some(site) = definition(node, source, action)
    {
        detail.push_str(" | ");
        detail.push_str(&site);
    }
    if !matches!(
        node.parent()?.kind(),
        "program" | "compound_statement" | "subshell"
    ) {
        return Some(detail);
    }
    for later in [false, true] {
        let mut cursor = node;
        while let Some(other) = adjacent(cursor, later) {
            cursor = other;
            if let Some(sibling) = trap(other, source)
                && sibling
                    .events
                    .iter()
                    .any(|event| current.events.contains(event))
            {
                let direction = if later { "later" } else { "earlier" };
                detail.push_str(&format!(
                    " | {direction} :{} {} {}",
                    other.start_position().row + 1,
                    sibling.events.join(","),
                    sibling.action
                ));
                break;
            }
        }
    }
    if current.action == "reset" {
        for (later, direction) in [(false, "before"), (true, "after")] {
            if let Some(other) = adjacent(node, later)
                && other.kind() == "command"
                && trap(other, source).is_none()
            {
                detail.push_str(&format!(
                    " | {direction} :{} {}",
                    other.start_position().row + 1,
                    snippet(other, source)
                ));
            }
        }
    }
    Some(detail)
}

// Same-arm order at a command differs from a shared condition on two
// declarations. Neither settles which binding survives until a later call.
fn definition(node: Node<'_>, source: &str, name: &str) -> Option<String> {
    if node.has_error()
        || name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let mut site = node;
    if let Some(parent) = node.parent()
        && parent.kind() == "redirected_statement"
        && parent.child_by_field_name("body") == Some(node)
    {
        site = parent;
    }
    if let Some(detail) = same_arm(site, source, name) {
        return Some(detail);
    }
    let owner = std::iter::successors(node.parent(), Node::parent)
        .find(|p| p.kind() == "function_definition")?;
    if let Some(detail) = same_arm(owner, source, name) {
        return Some(detail);
    }
    if owner.parent()?.kind() != "program" {
        return None;
    }
    for list in std::iter::successors(owner.prev_named_sibling(), Node::prev_named_sibling)
        .filter(|n| n.kind() == "list" && !n.has_error())
    {
        let last = list.named_child_count().checked_sub(1)?;
        let function = list.named_child(last as u32)?;
        if names(function, source, name)
            && !list.next_sibling().is_some_and(|n| n.kind() == "&")
            && let Some(op) = function.prev_sibling()
            && matches!(op.kind(), "&&" | "||")
        {
            let test = op.prev_named_sibling()?;
            return Some(format!(
                "conditional {name} :{} after {} {}",
                function.start_position().row + 1,
                snippet(test, source),
                op.kind()
            ));
        }
    }
    None
}

fn names(node: Node<'_>, source: &str, name: &str) -> bool {
    node.kind() == "function_definition"
        && !node.has_error()
        && node
            .child_by_field_name("name")
            .is_some_and(|id| &source[id.byte_range()] == name)
        && !node.next_sibling().is_some_and(|n| n.kind() == "&")
}

fn same_arm(site: Node<'_>, source: &str, name: &str) -> Option<String> {
    let arm = site.parent()?;
    let kind = match arm.kind() {
        "if_statement" | "elif_clause" => "then",
        "else_clause" => "else",
        "case_item" => "case",
        "do_group" => "loop",
        _ => return None,
    };
    if arm.has_error() {
        return None;
    }
    let shared = site.kind() == "function_definition";
    let mut inside = kind != "then";
    let mut found = None;
    for sibling in arm.children(&mut arm.walk()) {
        if sibling.kind() == "then" {
            inside = true;
        }
        if sibling == site {
            if !inside {
                return None;
            }
            if !shared {
                break;
            }
        } else if inside && names(sibling, source, name) {
            if shared && found.is_some() {
                return None;
            }
            found = Some(sibling);
        }
    }
    let function = found?;
    let head = if kind == "loop" { arm.parent()? } else { arm };
    let relation = if shared { "shared" } else { "prior" };
    Some(format!(
        "{relation} {name} :{} {kind} :{}",
        function.start_position().row + 1,
        head.start_position().row + 1
    ))
}
