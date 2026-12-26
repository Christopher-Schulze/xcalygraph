//! Python exit scopes and source events for a returned name, not a path through the events.
//! Quote the actual binding or call so a child write cannot look like a rebind.

use super::super::local::refusal;
use super::{Index, Node as Subject, Value, Writer};
use crate::domain::{facts::SymKind, filetype::FileType};
use tree_sitter::Node;

const LIMIT: usize = 128;
const SELF_PREFIX: &str = "self.";

pub(super) struct Returned<'a> {
    path: &'a str,
    line: u32,
    byte: usize,
    detail: String,
}

// Reuse the scope parse. A cited return gets its events before unrelated edges.
pub(super) fn write_scopes<'a>(
    index: &'a Index,
    writer: &mut Writer,
    node: u32,
    all: bool,
    selected: Option<u32>,
) -> Option<Returned<'a>> {
    if index.file_of(node).file_type() != Some(FileType::Python) || writer.is_full() {
        return None;
    }
    let symbol = match index.node(node) {
        Subject::Symbol(s) if matches!(s.kind(), SymKind::Fn | SymKind::Method) => Some(s),
        Subject::File(_) if selected.is_some() => None,
        _ => return None,
    };
    let path = index.path_of(node);
    let source = writer.source(path)?;
    let line = symbol.map_or(1, |s| s.line);
    let (offset, body) = if let Some(s) = symbol {
        super::function_lines(source, line, s.end_line)?
    } else {
        (0, source)
    };
    let row = line as usize - 1;
    let stop = offset + body.len();
    let scopes = symbol.is_some()
        && (body.contains("with") || body.contains("finally"))
        && (body.contains("return") || body.contains("raise") || body.contains("yield"));
    let values = symbol.is_some() && all && body.contains("return ");
    let handlers = selected.is_some() && body.contains("except");
    let cited_line = selected
        .filter(|_| symbol.is_some() || handlers)
        .and_then(|at| at.checked_sub(line))
        .and_then(|row| super::function_lines(body, row + 1, row + 1));
    let actions = cited_line.is_some_and(|(_, text)| {
        text.contains("raise") || text.contains('(') && (handlers || body.contains("if"))
    });
    let argument_line = cited_line
        .filter(|_| symbol.is_some_and(|s| s.kind() == SymKind::Method))
        .filter(|(_, text)| text.contains(SELF_PREFIX));
    let guards = selected.is_some()
        && symbol.is_some_and(|s| s.kind() == SymKind::Method)
        && body.contains("self")
        && body.contains("if")
        && (body.contains("raise") || body.contains("return"));
    if (symbol.is_some() && body.len() > 32768)
        || !(scopes || values || handlers || guards || actions || argument_line.is_some())
        || source[..offset].contains('\u{fffd}')
    {
        return None;
    }
    let code = body.trim_start_matches([' ', '\t']);
    let start = stop - code.len();
    let tree = super::super::local::parse(path, code, FileType::Python)?;
    let root = tree.root_node();
    let source = code;
    let suite = if let Some(s) = symbol {
        let function = root.named_child(0)?;
        if function.kind() != "function_definition"
            || function.has_error()
            || &source[function.child_by_field_name("name")?.byte_range()] != index.string(s.name)
        {
            return None;
        }
        function.child_by_field_name("body")?
    } else {
        root
    };
    let mut statements = Vec::new();
    let complete = collect(suite, 0, &mut statements)?;
    let value = if values && complete {
        events(&statements, source, row, start).map(|detail| Returned {
            path,
            line,
            byte: start,
            detail,
        })
    } else {
        None
    };
    if scopes || handlers || guards || actions || argument_line.is_some() {
        let mut shown = std::collections::HashMap::new();
        let mut rows = Vec::new();
        if guards
            && let Some(selected) = selected
            && let Some((site, detail)) = state_guards(suite, source, line, selected)
        {
            rows.push((
                line + site.start_position().row as u32,
                start + site.start_byte(),
                detail,
            ));
        }
        let guard_exit_shown = !rows.is_empty();
        if handlers {
            for &site in &statements {
                let at = line + site.start_position().row as u32;
                if Some(at) == selected
                    && let Some(detail) = protected(site, source, line)
                {
                    rows.push((at, start + site.start_byte(), detail));
                }
            }
        }
        if let Some((at, text)) = argument_line {
            for (i, _) in text.match_indices(SELF_PREFIX) {
                let byte = offset + at + i;
                if let Some(detail) = passed_attribute(suite, source, byte - start, line) {
                    rows.push((selected?, byte, detail));
                }
            }
        }
        if complete && (scopes || actions) {
            // Reserve full witnesses for a cited action or suspension.
            let cited = |site: Node<'_>| Some(line + site.start_position().row as u32) == selected;
            let action = |site: Node<'_>| {
                cited(site)
                    && !guard_exit_shown
                    && (site.kind() == "raise_statement" || handler_exit(site) || passes_name(site))
            };
            if body.contains("yield") {
                statements.sort_by_key(|&site| {
                    if action(site) || cited(site) && is_yield(site) {
                        0
                    } else if is_yield(site) {
                        2
                    } else {
                        1
                    }
                });
            } else if selected.is_some()
                && let Some(i) = statements.iter().position(|&s| action(s))
            {
                statements[..=i].rotate_right(1);
            }
            for &site in &statements {
                let show_action = action(site);
                if (scopes || show_action)
                    && let Some(detail) = exit_scope(site, source, line, show_action, &mut shown)
                {
                    rows.push((
                        line + site.start_position().row as u32,
                        start + site.start_byte(),
                        detail,
                    ));
                }
            }
        }
        for (at, byte, detail) in rows {
            super::write_scope(writer, path, at, byte, &detail);
        }
    }
    let value = value?;
    if let Some(selected) = selected
        && statements.iter().any(|site| {
            site.kind() == "return_statement" && line + site.start_position().row as u32 == selected
        })
    {
        value.write(writer);
        return None;
    }
    Some(value)
}

// Only adjacent top-level guards. A call or an intervening write may change
// the state, and an alternative can let the method continue by another route.
fn state_guards<'t>(
    suite: Node<'t>,
    source: &str,
    line: u32,
    selected: u32,
) -> Option<(Node<'t>, String)> {
    let at = |n: Node<'_>| line + n.start_position().row as u32;
    let own = |n: Node<'_>| {
        n.kind() == "attribute"
            && n.child_by_field_name("object")
                .is_some_and(|obj| &source[obj.byte_range()] == "self")
    };
    let mut walk = suite.walk();
    let mut siblings = suite
        .named_children(&mut walk)
        .filter(|n| !n.is_extra())
        .peekable();
    while let Some(first) = siblings.next() {
        if at(first) > selected {
            break;
        }
        let Some(exit) = refusal(first) else { continue };
        let mut branches = vec![(first, exit)];
        let mut cited = at(first) == selected || at(exit) == selected;
        while let Some(next) = siblings.peek().copied()
            && let Some(end) = refusal(next)
        {
            branches.push((next, end));
            siblings.next();
            cited |= at(next) == selected || at(end) == selected;
        }
        let write = siblings.peek().copied().filter(|n| {
            n.kind() == "expression_statement"
                && n.named_child(0).is_some_and(|a| {
                    a.kind() == "assignment" && a.child_by_field_name("left").is_some_and(own)
                })
        });
        if !(cited || write.is_some_and(|w| at(w) == selected))
            || (branches.len() == 1 && write.is_none())
        {
            continue;
        }
        if !branches.iter().any(|(b, _)| {
            b.child_by_field_name("condition")
                .is_some_and(|test| super::super::local::contains_node(test, own) == Some(true))
        }) {
            continue;
        }
        let mut detail = String::from("guards");
        for (branch, exit) in branches {
            // A comment between test and exit must not crowd out the exit.
            super::source_lines(&mut detail, header_source(branch, source)?, at(branch));
            super::source_lines(&mut detail, &source[exit.byte_range()], at(exit));
        }
        if let Some(write) = write {
            detail.push_str(" | next");
            super::source_lines(&mut detail, &source[write.byte_range()], at(write));
        }
        return Some((first, detail));
    }
    None
}

impl Returned<'_> {
    pub(super) fn write(self, writer: &mut Writer) {
        let Self {
            path,
            line,
            byte,
            detail,
        } = self;
        writer.location_line(
            "value",
            path,
            line,
            &format!("+{byte} {detail}"),
            &[
                ("t", Value::Str("value")),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(line))),
                ("byte", Value::Int(byte as u64)),
                ("expression", Value::Str(&detail)),
                ("conf", Value::Str("exact")),
            ],
        );
    }
}

fn header_source<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let colon = node
        .children(&mut node.walk())
        .find(|child| child.kind() == ":")?;
    source.get(node.start_byte()..colon.end_byte())
}

fn header<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let raw = header_source(node, source)?;
    Some(if raw.len() <= 96 && !raw.chars().any(char::is_control) {
        raw
    } else {
        "…"
    })
}

fn guarded_block(node: Node<'_>, parent: Node<'_>) -> bool {
    node.kind() == "block"
        && matches!(
            parent.kind(),
            "if_statement" | "elif_clause" | "else_clause" | "except_clause" | "finally_clause"
        )
}

// Only the protected suite enters these handlers. In particular a failure in
// the cleanup itself can escape to an outer handler, never to its siblings.
fn protected(mut node: Node<'_>, source: &str, line: u32) -> Option<String> {
    let at = |n: Node<'_>| line + n.start_position().row as u32;
    let mut snippets = std::collections::HashMap::new();
    let mut frames = Vec::new();
    let mut guards = Vec::new();
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "try_statement" if parent.child_by_field_name("body") == Some(node) => {
                if parent.has_error() {
                    return None;
                }
                let mut frame = String::new();
                for clause in parent
                    .named_children(&mut parent.walk())
                    .filter(|n| n.kind() == "except_clause")
                {
                    frame.push_str(&format!(" :{} {}", at(clause), header(clause, source)?));
                    let body = clause
                        .named_children(&mut clause.walk())
                        .find(|n| n.kind() == "block")?;
                    for (i, action) in body
                        .named_children(&mut body.walk())
                        .filter(|n| !n.is_extra())
                        .enumerate()
                    {
                        if i == 2 {
                            frame.push_str(" …");
                            break;
                        }
                        let text = super::snippet(action, source);
                        if let Some(first) = snippets.get(&text) {
                            frame.push_str(&format!(" :{} ~:{first}", at(action)));
                        } else {
                            frame.push_str(&format!(" :{} {text}", at(action)));
                            snippets.insert(text, at(action));
                        }
                    }
                }
                if !frame.is_empty() {
                    frames.push(format!("try :{}{frame}", at(parent)));
                }
            }
            _ if guarded_block(node, parent) => {
                guards.push(format!(" :{} {}", at(parent), header(parent, source)?));
            }
            "function_definition" | "class_definition" => break,
            _ => {}
        }
        node = parent;
    }
    guards.reverse();
    (!frames.is_empty()).then(|| format!("protected{} | {}", guards.concat(), frames.join(" > ")))
}

// A method or field passed as a value is not a call to that method.
fn passed_attribute(suite: Node<'_>, source: &str, byte: usize, line: u32) -> Option<String> {
    let value = suite.named_descendant_for_byte_range(byte, byte + SELF_PREFIX.len())?;
    if value.kind() != "attribute"
        || value.start_byte() != byte
        || value.child_by_field_name("object")?.kind() != "identifier"
    {
        return None;
    }
    let mut args = value.parent()?;
    let (expansion, keyword) = match args.kind() {
        "keyword_argument" => (
            "",
            format!(
                " {}=",
                super::snippet(args.child_by_field_name("name")?, source)
            ),
        ),
        "list_splat" => ("*", String::new()),
        "dictionary_splat" => ("**", String::new()),
        "argument_list" => ("", String::new()),
        _ => return None,
    };
    if args.kind() != "argument_list" {
        args = args.parent()?;
    }
    let mut node = args.parent()?;
    if args.kind() != "argument_list" || node.kind() != "call" {
        return None;
    }
    let at = |n: Node<'_>| line + n.start_position().row as u32;
    let recipient = node.child_by_field_name("function")?;
    let mut detail = format!(
        "pass {expansion}{} to :{} {}{keyword}",
        super::snippet(value, source),
        at(node),
        super::snippet(recipient, source)
    );
    let mut guards = Vec::new();
    while node != suite {
        let parent = node.parent()?;
        match parent.kind() {
            "class_definition" | "function_definition" | "lambda" => return None,
            _ if guarded_block(node, parent) => {
                guards.push(format!(" :{} {}", at(parent), header(parent, source)?));
            }
            _ => {}
        }
        node = parent;
    }
    for guard in guards.into_iter().rev() {
        detail.push_str(&guard);
    }
    Some(detail)
}

fn is_yield(site: Node<'_>) -> bool {
    site.kind() == "expression_statement"
        && site
            .named_child(0)
            .is_some_and(|expr| expr.kind() == "yield")
}

fn passes_name(site: Node<'_>) -> bool {
    if site.kind() != "expression_statement" {
        return false;
    }
    site.named_child(0)
        .filter(|expr| expr.kind() == "call")
        .and_then(|call| call.child_by_field_name("arguments"))
        .is_some_and(|args| {
            args.kind() == "argument_list"
                && args.named_child_count() == 1
                && args
                    .named_child(0)
                    .is_some_and(|arg| arg.kind() == "identifier")
        })
}

fn handler_exit(site: Node<'_>) -> bool {
    if !matches!(site.kind(), "raise_statement" | "return_statement") {
        return false;
    }
    let clause = site
        .parent()
        .filter(|block| block.kind() == "block")
        .and_then(|block| block.parent());
    clause.is_some_and(|node| {
        node.kind() == "finally_clause"
            || node.kind() == "except_clause" && site.kind() == "raise_statement"
    })
}

// Show siblings, not an execution trace. A preceding call may itself fail.
fn handler_actions(detail: &mut String, site: Node<'_>, source: &str, line: u32) {
    let mut previous = std::iter::successors(site.prev_named_sibling(), |n| n.prev_named_sibling())
        .filter(|n| !n.is_extra());
    let last = previous.next();
    let earlier = previous.next();
    if previous.next().is_some() {
        detail.push_str(" …");
    }
    for action in [earlier, last, Some(site)].into_iter().flatten() {
        super::source_lines(
            detail,
            &source[action.byte_range()],
            line + action.start_position().row as u32,
        );
    }
}

// Lexical nesting only. A raise may be caught and a yield suspends in place.
fn exit_scope(
    mut node: Node<'_>,
    source: &str,
    line: u32,
    show_action: bool,
    shown: &mut std::collections::HashMap<u32, usize>,
) -> Option<String> {
    let site = node;
    let kind = match site.kind() {
        "return_statement" => "return",
        "raise_statement" => "raise",
        _ if is_yield(site) => "suspend",
        _ if show_action => "call",
        _ => return None,
    };
    let at = |n: Node<'_>| line + n.start_position().row as u32;
    // Only abbreviate an unambiguous earlier witness. Two managers can
    // occupy a single line, in which case both expressions matter.
    let mut repeated = |n: Node<'_>| shown.insert(at(n), n.start_byte()) == Some(n.start_byte());
    let mut exits = Vec::new();
    let mut guards = Vec::new();
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "with_statement" if kind != "call" => {
                let mut walk = parent.walk();
                let clause = parent
                    .named_children(&mut walk)
                    .find(|n| n.kind() == "with_clause")?;
                let asynchronous = parent.child(0)?.kind() == "async";
                let mode = if asynchronous { "async with" } else { "with" };
                for i in (0..clause.named_child_count() as u32).rev() {
                    let item = clause.named_child(i)?;
                    if item.kind() == "with_item" {
                        if repeated(item) {
                            exits.push(format!(":{}", at(item)));
                        } else {
                            exits.push(format!(
                                "{mode} :{} {}",
                                at(item),
                                super::snippet(item, source)
                            ));
                        }
                    }
                }
            }
            "try_statement" if kind != "call" && node.kind() != "finally_clause" => {
                let mut walk = parent.walk();
                if let Some(clause) = parent
                    .named_children(&mut walk)
                    .find(|n| n.kind() == "finally_clause")
                {
                    if repeated(clause) {
                        exits.push(format!("finally :{}", at(clause)));
                    } else {
                        let body = clause
                            .named_children(&mut clause.walk())
                            .find(|n| n.kind() == "block")?;
                        let first = body
                            .named_children(&mut body.walk())
                            .find(|n| n.kind() != "comment")?;
                        exits.push(format!(
                            "finally :{} :{} {}",
                            at(clause),
                            at(first),
                            super::snippet(first, source)
                        ));
                    }
                }
            }
            "finally_clause" | "for_statement" | "while_statement"
                if show_action && node.kind() == "block" =>
            {
                guards.push(parent);
            }
            "if_statement"
                if show_action && matches!(node.kind(), "elif_clause" | "else_clause") =>
            {
                // Earlier tests belong to this chain, never quote their bodies.
                let first = guards.len();
                guards.push(parent);
                for arm in parent
                    .named_children(&mut parent.walk())
                    .take_while(|&n| n != node)
                {
                    if arm.kind() == "elif_clause" {
                        guards.push(arm);
                    }
                }
                guards[first..].reverse();
            }
            "if_statement" | "elif_clause" | "else_clause" | "except_clause"
                if node.kind() == "block" =>
            {
                guards.push(parent);
            }
            "function_definition" => break,
            _ => {}
        }
        node = parent;
    }
    if kind == "call"
        && !guards
            .iter()
            .any(|g| matches!(g.kind(), "if_statement" | "except_clause"))
    {
        return None;
    }
    if exits.is_empty() && !show_action {
        return None;
    }
    let mut detail = kind.to_owned();
    if kind == "suspend" {
        detail.push(' ');
        detail.push_str(&super::snippet(site, source));
    }
    for guard in guards.into_iter().rev() {
        if show_action
            && guard.kind() == "if_statement"
            && let Some(previous) = guard.prev_named_sibling()
            && let Some(exit) = refusal(previous)
        {
            super::source_lines(&mut detail, header_source(previous, source)?, at(previous));
            super::source_lines(&mut detail, &source[exit.byte_range()], at(exit));
        }
        detail.push_str(&format!(" :{}", at(guard)));
        // A finalizer header cannot stand in for its first cleanup statement.
        if guard.kind() == "finally_clause" || !repeated(guard) {
            detail.push(' ');
            detail.push_str(header(guard, source)?);
        }
    }
    if show_action {
        if handler_exit(site) {
            handler_actions(&mut detail, site, source, line);
        } else {
            super::source_lines(&mut detail, &source[site.byte_range()], at(site));
        }
    }
    if !exits.is_empty() {
        detail.push_str(" | ");
        detail.push_str(&exits.join(" > "));
    }
    Some(detail)
}

fn events(statements: &[Node<'_>], source: &str, row: usize, start: usize) -> Option<String> {
    let mut returned = None;
    for site in statements {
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
    let render = |partial| event_list(statements, source, (row, start), word, partial);
    render(false).or_else(|| {
        if source.contains("except") || source.contains("finally") {
            render(true)
        } else {
            None
        }
    })
}

fn event_list(
    statements: &[Node<'_>],
    source: &str,
    origin: (usize, usize),
    word: &str,
    partial: bool,
) -> Option<String> {
    let mut details = String::new();
    let mut interesting = false;
    for &site in statements {
        // A bare rethrow has no expression but is itself a relevant exit.
        let expr = site
            .named_child(0)
            .or_else(|| (site.kind() == "raise_statement").then_some(site))?;
        let exit = matches!(site.kind(), "return_statement" | "raise_statement");
        let target = expr
            .child_by_field_name("left")
            .filter(|_| matches!(expr.kind(), "assignment" | "augmented_assignment"));
        let binds = target.is_some_and(|t| &source[t.byte_range()] == word);
        let child = target.is_some_and(|t| projection(t, source, word));
        let rhs = if target.is_some() {
            let Some(value) = expr.child_by_field_name("right") else {
                // A standalone annotation does not bind the name.
                continue;
            };
            value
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
        if partial && !binds && !receiver && site.kind() != "return_statement" {
            continue;
        }
        interesting |= !partial
            && (child
                || passes
                || (binds && rhs.kind() == "await" && &source[call.byte_range()] == word));
        let text = source.get(site.byte_range())?;
        let event = if text.len() > 192
            || text.contains(['\r', '\n']) && text.contains(['#', '\'', '"', '\\'])
        {
            // A long error message is irrelevant to the exit. Never rewrite a literal.
            if site.kind() != "raise_statement" || passes || expr.kind() != "call" {
                return None;
            }
            let error = expr.child_by_field_name("function")?;
            if error.kind() != "identifier" {
                return None;
            }
            format!("raise {}(...)", &source[error.byte_range()])
        } else {
            text.lines().map(str::trim).collect::<Vec<_>>().join(" ")
        };
        let in_handler = append(&mut details, site, source, origin, &event, partial)?;
        interesting |= receiver && in_handler;
        if details.len() > 1024 {
            return None;
        }
    }
    let marker = if partial { " partial" } else { "" };
    interesting.then(|| format!("sites {word}{marker}{details}"))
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
fn collect<'a>(node: Node<'a>, depth: usize, out: &mut Vec<Node<'a>>) -> Option<bool> {
    if depth > 32 || node.named_child_count() > LIMIT {
        return None;
    }
    let mut complete = true;
    for i in 0..node.named_child_count() as u32 {
        let child = node.named_child(i)?;
        match child.kind() {
            "block" | "if_statement" | "elif_clause" | "else_clause" | "with_statement"
            | "for_statement" | "while_statement" | "try_statement" | "except_clause"
            | "finally_clause" => complete &= collect(child, depth + 1, out)?,
            "return_statement" | "raise_statement" | "expression_statement" => out.push(child),
            // An unsupported sibling cannot change a cited statement's ancestors.
            // Whole-function exit and value analysis still requires full coverage.
            "match_statement" => complete = false,
            _ => {}
        }
        if out.len() > LIMIT {
            return None;
        }
    }
    Some(complete)
}

fn append(
    detail: &mut String,
    site: Node<'_>,
    source: &str,
    (row, start): (usize, usize),
    text: &str,
    partial: bool,
) -> Option<bool> {
    let mut parent = site.parent()?;
    let mut guards = Vec::new();
    let mut in_handler = false;
    while parent.kind() != "function_definition" {
        if parent.kind() == "block" {
            let outer = parent.parent()?;
            if outer.kind() != "function_definition" {
                in_handler |= matches!(outer.kind(), "except_clause" | "finally_clause");
                let header = header_source(outer, source)?;
                if header.len() > 100 || header.chars().any(char::is_control) {
                    if !partial {
                        return None;
                    }
                    guards.push(std::borrow::Cow::Owned(format!(
                        "{} :{}…",
                        outer.child(0)?.kind(),
                        row + outer.start_position().row + 1
                    )));
                } else if !partial
                    && outer.kind() == "else_clause"
                    && outer.parent()?.kind() == "if_statement"
                {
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
    Some(in_handler)
}
