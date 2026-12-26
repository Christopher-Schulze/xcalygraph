//! Direct on.exit syntax. A braced expression can be passed to another
//! function for delayed evaluation, so its line is not a runtime owner.

use super::super::show::{snippet, source_lines};
use tree_sitter::Node;

pub(super) fn exit_site(call: Node<'_>, source: &str) -> Option<String> {
    let block = call.parent()?;
    if block.kind() != "braced_expression" {
        return None;
    }
    let (mode, action) = registration(call, source)?;
    let mut detail = format!("on.exit {mode} block :{}", block.start_position().row + 1);
    if let Some(action) = action {
        source_lines(
            &mut detail,
            &source[action.byte_range()],
            action.start_position().row as u32 + 1,
        );
    }
    if let Some(branch) = block.parent()
        && branch.kind() == "if_statement"
        && let Some(test) = branch.child_by_field_name("condition")
        && test != block
    {
        let arm = if branch.child_by_field_name("alternative") == Some(block) {
            "else"
        } else {
            "if"
        };
        detail.push_str(&format!(
            " | {arm} :{} {}",
            test.start_position().row + 1,
            snippet(test, source)
        ));
    }
    let mut earlier = std::iter::successors(call.prev_named_sibling(), Node::prev_named_sibling)
        .filter_map(|s| registration(s, source).map(|pair| (s, pair)));
    for (prior, (mode, action)) in earlier.by_ref().take(2) {
        detail.push_str(&format!(
            " | prior :{} {mode}",
            prior.start_position().row + 1
        ));
        if let Some(action) = action {
            detail.push(' ');
            detail.push_str(&snippet(action, source));
        }
    }
    if earlier.next().is_some() {
        detail.push_str(" …");
    }
    Some(detail)
}

fn registration<'tree>(
    call: Node<'tree>,
    source: &str,
) -> Option<(&'static str, Option<Node<'tree>>)> {
    if call.kind() != "call" || call.has_error() {
        return None;
    }
    let name = &source[call.child_by_field_name("function")?.byte_range()];
    if !matches!(name, "on.exit" | "base::on.exit") {
        return None;
    }
    let args = call.child_by_field_name("arguments")?;
    let Some([expr, add, after]) = slots(args, source) else {
        return Some(("mode?", Some(args)));
    };
    let literal = |n: Node<'_>| &source[n.byte_range()];
    let mode = match (add.map(literal), after.map(literal)) {
        (None | Some("FALSE"), _) if expr.is_none() => "clear",
        (None | Some("FALSE"), _) => "replace",
        (Some("TRUE"), None | Some("TRUE")) => "append",
        (Some("TRUE"), Some("FALSE")) => "prepend",
        _ => return Some(("mode?", Some(args))),
    };
    Some((mode, expr))
}

// R binds exact names before positional arguments. Omitted slots, partial
// names and forwarded dots require evaluation or more matching rules.
fn slots<'tree>(args: Node<'tree>, source: &str) -> Option<[Option<Node<'tree>>; 3]> {
    let mut named = [None; 3];
    let mut positional = [None; 3];
    let mut count = 0;
    let mut comma = false;
    for arg in args
        .named_children(&mut args.walk())
        .filter(|n| !n.is_extra())
    {
        if arg.kind() == "comma" && !comma && (count > 0 || named.iter().any(Option::is_some)) {
            comma = true;
            continue;
        }
        if arg.kind() != "argument" {
            return None;
        }
        comma = false;
        let value = arg.child_by_field_name("value")?;
        if &source[value.byte_range()] == "..." {
            return None;
        }
        if let Some(name) = arg.child_by_field_name("name") {
            let slot = ["expr", "add", "after"]
                .iter()
                .position(|&s| s == &source[name.byte_range()])?;
            if named[slot].replace(value).is_some() {
                return None;
            }
        } else {
            *positional.get_mut(count)? = Some(value);
            count += 1;
        }
    }
    let mut free = named.iter_mut().filter(|s| s.is_none());
    for value in positional.into_iter().flatten() {
        *free.next()? = Some(value);
    }
    (!comma).then_some(named)
}
