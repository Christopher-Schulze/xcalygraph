//! Literal signal operands and adjacent trap statements. Shell state can
//! outlive a function or change inside a call, so only cite source order.

use super::super::show::snippet;
use tree_sitter::Node;

struct Trap<'a> {
    events: Vec<&'a str>,
    action: String,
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
                format!("{mode} {}", snippet(first, source))
            }
        }
    };
    for arg in args {
        events.push(signal(&source[arg.byte_range()])?);
    }
    Some(Trap { events, action })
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

pub(super) fn trap_site(node: Node<'_>, source: &str) -> Option<String> {
    let current = trap(node, source)?;
    let mut detail = format!("trap {} {}", current.events.join(","), current.action);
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
