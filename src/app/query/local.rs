//! TypeScript declaration and enclosing function at a cited line or by exact spelling.
//! A local binding never becomes an export or a target of the card's edges.
//! The same cited-line walk identifies exits and statements inside protected regions.
//! Rust drop calls also use the selected line, including calls inside closures.

use super::{Value, Writer};
use crate::domain::filetype::FileType;
use crate::extract::lang;
use tree_sitter::{Node, Parser, Tree};

mod bash;
mod c;
mod r;
mod rust;

pub(super) fn parse(path: &str, source: &str, language: FileType) -> Option<Tree> {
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
    #[cfg(feature = "lang-commonlisp")]
    if language == FileType::Lisp
        && let Some(masked) = lang::commonlisp::mask(source.as_bytes())
    {
        return parser.parse(masked, None);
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
    if (matches!(
        language,
        FileType::ObjC
            | FileType::Dart
            | FileType::Julia
            | FileType::Scala
            | FileType::Kotlin
            | FileType::Groovy
    ) && !source.contains("finally"))
        || (language == FileType::JavaScript
            && !source.contains("catch")
            && !source.contains("finally"))
        || (language == FileType::Java && !source.contains("try"))
        || (language == FileType::R && !source.contains("on.exit"))
        || (matches!(language, FileType::Elixir | FileType::Erlang) && !source.contains("after"))
        || (language == FileType::C && !source.contains("goto"))
        || (language == FileType::Cpp && !source.contains("return"))
        || (language == FileType::Ruby && !source.contains("ensure"))
        || (matches!(language, FileType::Swift | FileType::Zig) && !source.contains("defer"))
        || (language == FileType::CSharp
            && !source.contains("using")
            && !source.contains("finally"))
        || (language == FileType::Rust
            && !source.lines().nth(line as usize - 1).is_some_and(|row| {
                row.contains('?') || row.contains("drop") || row.contains("return")
            }))
        || (language == FileType::Bash
            && !source.contains("trap")
            && !source.contains('(')
            && !source.contains("function"))
    {
        return;
    }
    if matches!(
        language,
        FileType::Groovy | FileType::Apex | FileType::VbNet
    ) {
        if !source.contains('\u{fffd}') {
            let rows: Vec<_> =
                crate::extract::site_guards::token_finalizers(language, source, line)
                    .into_iter()
                    .map(|row| {
                        (
                            row.byte,
                            format!(
                                "try :{} finally :{} :{} {}",
                                row.entry,
                                row.cleanup,
                                row.line,
                                super::show::abbreviated(row.action)
                            ),
                        )
                    })
                    .collect();
            for (byte, detail) in rows {
                super::show::write_scope(writer, path, line, byte, &detail);
            }
        }
        return;
    }
    let Some(tree) = parse(path, source, language) else {
        return;
    };
    let row = line as usize - 1;
    let mut julia_gap = false;
    let mut paired = false;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.start_position().row <= row && node.end_position().row >= row {
            if language == FileType::Julia
                && (node.is_error() || (node.kind() == "try_statement" && node.has_error()))
            {
                julia_gap = true;
            }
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
                    (FileType::Lisp, "list_lit") => writer
                        .source(path)
                        .and_then(|text| unwind_scope(node, text)),
                    (FileType::R, "call") => writer
                        .source(path)
                        .and_then(|text| r::exit_site(node, text)),
                    (FileType::Elixir, "call" | "after_block" | "pair")
                    | (
                        FileType::Erlang,
                        "try_expr" | "try_after" | "receive_expr" | "receive_after",
                    ) => writer.source(path).and_then(|text| after_scope(node, text)),
                    (FileType::Pascal, "try" | "kFinally")
                    | (FileType::Julia | FileType::ObjC, "try_statement" | "finally_clause")
                    | (
                        FileType::Kotlin | FileType::Scala,
                        "try_expression" | "finally_clause" | "finally_block",
                    ) => writer
                        .source(path)
                        .and_then(|text| paired_finalizers(node, text, language)),
                    (FileType::Zig, "try_expression" | "return_expression")
                    | (FileType::Swift, "control_transfer_statement") => writer
                        .source(path)
                        .and_then(|text| block_defers(node, text)),
                    (FileType::Ruby, _) if node.is_named() && !node.is_extra() => {
                        writer.source(path).and_then(|text| ruby_ensure(node, text))
                    }
                    (FileType::C, "goto_statement") | (FileType::Cpp, "return_statement") => writer
                        .source(path)
                        .and_then(|text| c::exit_scope(node, text)),
                    (FileType::Bash, "command") => writer
                        .source(path)
                        .and_then(|text| bash::command_site(node, text)),
                    (FileType::Rust, "return_expression") => writer
                        .source(path)
                        .and_then(|text| rust::error_return(node, text)),
                    (FileType::Rust, "?") => writer
                        .source(path)
                        .and_then(|text| rust::try_site(node, text)),
                    (FileType::Rust, "call_expression") => writer
                        .source(path)
                        .and_then(|text| rust::drop_site(node, text)),
                    (FileType::JavaScript | FileType::TypeScript, "property_identifier")
                        if writer.source(path).and_then(|s| s.get(node.byte_range()))
                            == Some("catch") =>
                    {
                        writer
                            .source(path)
                            .and_then(|text| exit_scope(node, text, language))
                    }
                    (
                        FileType::JavaScript | FileType::TypeScript,
                        "expression_statement" | "lexical_declaration" | "variable_declaration",
                    )
                    | (FileType::Php | FileType::Dart, "return_statement" | "throw_expression")
                    | (FileType::Dart, "rethrow_statement")
                    | (FileType::CSharp, "local_declaration_statement" | "expression_statement")
                    | (
                        FileType::Java
                        | FileType::JavaScript
                        | FileType::TypeScript
                        | FileType::CSharp,
                        "return_statement" | "throw_statement",
                    ) => writer
                        .source(path)
                        .and_then(|text| exit_scope(node, text, language)),
                    _ => None,
                }
            {
                super::show::write_scope(writer, path, line, node.start_byte(), &detail);
                paired = true;
            }
            if cursor.goto_first_child() {
                continue;
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                if julia_gap
                    && !paired
                    && writer
                        .source(path)
                        .and_then(|s| s.lines().nth(row))
                        .is_some_and(|s| {
                            s.split_whitespace()
                                .any(|word| matches!(word, "try" | "finally"))
                        })
                {
                    let text = format!("! {path}:{line} cleanup unknown (parse error)");
                    writer.line(
                        &text,
                        &[("t", Value::Str("note")), ("name", Value::Str(&text))],
                    );
                }
                return;
            }
        }
    }
}

fn unwind_scope(site: Node<'_>, source: &str) -> Option<String> {
    use super::show::snippet;
    let operator = |node: Node<'_>, name: &str| {
        let word = &source[node.byte_range()];
        let symbol = word.rsplit_once(':').map_or(word, |(package, symbol)| {
            if package.eq_ignore_ascii_case("cl") || package.eq_ignore_ascii_case("common-lisp") {
                symbol
            } else {
                word
            }
        });
        symbol.eq_ignore_ascii_case(name)
    };
    let mut cursor = site.walk();
    let mut forms = site.children_by_field_name("value", &mut cursor);
    if !operator(forms.next()?, "unwind-protect") {
        return None;
    }
    let mut template = false;
    for parent in std::iter::successors(site.parent(), Node::parent) {
        match parent.kind() {
            "quoting_lit" | "vec_lit" | "defun_header" => return None,
            "syn_quoting_lit" => template = true,
            "list_lit"
                if parent
                    .child_by_field_name("value")
                    .is_some_and(|head| operator(head, "quote")) =>
            {
                return None;
            }
            _ => {}
        }
    }
    let uncertain = |form: Node<'_>| {
        matches!(
            form.kind(),
            "include_reader_macro" | "unquote_splicing_lit" | "#" | "."
        )
    };
    let body = forms.next()?;
    let mut detail = if template {
        "template unwind-protect"
    } else {
        "unwind-protect"
    }
    .to_owned();
    if uncertain(body) {
        return Some(format!("{detail} ?"));
    }
    // Unknown syntax inside a closed protected list cannot supply cleanup
    // forms. Keep its boundary only if every other child parsed intact.
    if site.has_error() {
        if body.kind() != "list_lit"
            || body
                .child_by_field_name("close")
                .is_none_or(|n| n.is_missing())
            || site
                .children(&mut site.walk())
                .any(|n| n.has_error() && n != body)
        {
            return Some(format!("{detail} ?"));
        }
        detail.push_str(" partial");
    }
    detail.push_str(&format!(
        " :{} {} | cleanup",
        body.start_position().row + 1,
        snippet(body, source)
    ));
    let mut actions = forms.peekable();
    actions.peek()?;
    for (i, action) in actions.enumerate() {
        if uncertain(action) {
            detail.push_str(" ?");
            break;
        }
        if i == 6 {
            detail.push_str(" …");
            break;
        }
        detail.push_str(&format!(
            " :{} {}",
            action.start_position().row + 1,
            snippet(action, source)
        ));
    }
    if let Some(parent) = site
        .parent()
        .filter(|n| n.kind() == "list_lit" && !n.has_error())
    {
        let mut walk = parent.walk();
        let mut parts = parent.children_by_field_name("value", &mut walk);
        if parts.next().is_some_and(|head| operator(head, "if"))
            && let Some(test) = parts.next().filter(|n| !uncertain(*n))
            && let Some(yes) = parts.next().filter(|n| !uncertain(*n))
            && (yes == site || parts.next() == Some(site))
        {
            let arm = if yes == site { "if" } else { "else" };
            detail.push_str(&format!(
                " | {arm} :{} {}",
                test.start_position().row + 1,
                snippet(test, source)
            ));
        }
    }
    Some(detail)
}

// Unlike Go, both languages register against the current block. The list
// describes lexical nesting only: a Swift throw may be caught inside it.
fn block_defers(site: Node<'_>, source: &str) -> Option<String> {
    let kind = match site.child(0)?.kind() {
        "throw_keyword" => "throw",
        token @ ("try" | "return") => token,
        _ => return None,
    };
    if site.has_error() {
        return None;
    }
    let mut node = site;
    let mut scopes = Vec::new();
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "function_declaration"
            | "test_declaration"
            | "lambda_literal"
            | "function_body"
            | "class_body"
            | "init_declaration" => break,
            "ERROR" => return None,
            "statements" | "block" => {
                // Swift directives are siblings. Walking backwards across the
                // end or an alternative leaves the exit's compilation arm.
                let mut conditional = 0usize;
                for prior in
                    std::iter::successors(node.prev_named_sibling(), Node::prev_named_sibling)
                {
                    let keyword = match prior.kind() {
                        "directive" => {
                            let directive = &source[prior.byte_range()];
                            if directive.starts_with("#endif") {
                                conditional += 1;
                            } else if directive.starts_with("#if") {
                                conditional = conditional.saturating_sub(1);
                            } else if directive.starts_with("#else") {
                                conditional = conditional.max(1);
                            }
                            continue;
                        }
                        _ if conditional != 0 => continue,
                        "defer_statement" => "defer",
                        "errdefer_statement" => "errdefer",
                        // Swift's grammar represents defer as a trailing closure.
                        "call_expression"
                            if parent.kind() == "statements"
                                && prior
                                    .named_child(0)
                                    .is_some_and(|id| &source[id.byte_range()] == "defer")
                                && prior
                                    .named_child(1)
                                    .and_then(|suffix| suffix.named_child(0))
                                    .is_some_and(|arg| arg.kind() == "lambda_literal") =>
                        {
                            "defer"
                        }
                        _ => continue,
                    };
                    if prior.has_error() {
                        return None;
                    }
                    let mut frame = keyword.to_owned();
                    let action = source[prior.byte_range()].strip_prefix(keyword)?;
                    super::show::source_lines(
                        &mut frame,
                        action,
                        prior.start_position().row as u32 + 1,
                    );
                    scopes.push(frame);
                }
            }
            _ => {}
        }
        node = parent;
    }
    (!scopes.is_empty()).then(|| format!("{kind} | {}", scopes.join(" > ")))
}

// A callback in the last expression may execute long after ensure. Only
// direct statements of the protected body share this source sequence.
fn ruby_ensure(site: Node<'_>, source: &str) -> Option<String> {
    let body = site.parent()?;
    if !matches!(body.kind(), "begin" | "body_statement")
        || body.has_error()
        || matches!(site.kind(), "ensure" | "rescue" | "else")
    {
        return None;
    }
    let mut last = site;
    let mut protected = true;
    let mut siblings = std::iter::successors(site.next_named_sibling(), Node::next_named_sibling);
    let clause = siblings.find(|n| {
        match n.kind() {
            "ensure" => return true,
            "rescue" | "else" => protected = false,
            _ if protected && !n.is_extra() => last = *n,
            _ => {}
        }
        false
    })?;
    let at = |n: Node<'_>| n.start_position().row + 1;
    let cite = |n: Node<'_>| format!(":{} {}", at(n), super::show::snippet(n, source));
    let mut parts = Vec::new();
    if body.kind() == "begin"
        && let Some(arm) = body.parent()
        && arm.kind() == "then"
        && let Some(branch) = arm.parent()
        && matches!(branch.kind(), "if" | "unless" | "elsif")
    {
        parts.push(format!(
            "{} {}",
            branch.kind(),
            cite(branch.child_by_field_name("condition")?)
        ));
    }
    if body.kind() == "begin"
        && matches!(body.parent()?.kind(), "body_statement" | "begin" | "then")
        && let Some(before) =
            std::iter::successors(body.prev_named_sibling(), Node::prev_named_sibling)
                .find(|v| !v.is_extra())
    {
        parts.push(format!("before {}", cite(before)));
    }
    parts.push(super::show::snippet(site, source));
    if last != site {
        parts.push(format!("last {}", cite(last)));
    }
    let mut cleanup = format!("ensure :{}", at(clause));
    for (i, action) in clause
        .named_children(&mut clause.walk())
        .filter(|n| !n.is_extra())
        .enumerate()
    {
        if i == 2 {
            cleanup.push_str(" …");
            break;
        }
        cleanup.push(' ');
        cleanup.push_str(&cite(action));
        if matches!(action.kind(), "if" | "unless")
            && let Some(arm) = action.child_by_field_name("consequence")
            && let Some(first) = arm.named_children(&mut arm.walk()).find(|n| !n.is_extra())
            && at(first) > at(action)
        {
            cleanup.push_str(&format!(" then {}", cite(first)));
        }
    }
    parts.push(cleanup);
    Some(parts.join(" | "))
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

fn condition(branch: Node<'_>, source: &str, language: FileType) -> Option<String> {
    if language != FileType::Dart {
        return Some(super::show::snippet(
            branch.child_by_field_name("condition")?,
            source,
        ));
    }
    // Include Dart case patterns, which are outside the condition field.
    let mut walk = branch.walk();
    let mut children = branch.children(&mut walk);
    let start = children.find(|n| n.kind() == "(")?.start_byte();
    let end = children.find(|n| n.kind() == ")")?.end_byte();
    Some(super::show::abbreviated(&source[start..end]))
}

// A receive timeout runs on a different path from a try cleanup. Keep the
// immediate syntactic owner even when one sits inside the other.
fn after_scope(site: Node<'_>, source: &str) -> Option<String> {
    let owner = match site.kind() {
        "try_after" | "receive_after" => site.parent()?,
        "after_block" => site.parent()?.parent()?,
        "pair" => site.parent()?.parent()?.parent()?,
        _ => site,
    };
    let line = |n: Node<'_>| n.start_position().row + 1;
    if site != owner && line(site) == line(owner) {
        return None;
    }
    fn child<'tree>(n: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
        n.named_children(&mut n.walk()).find(|c| c.kind() == kind)
    }
    let (kind, clause) = match owner.kind() {
        "try_expr" => ("try", owner.child_by_field_name("after")?),
        "receive_expr" => ("receive", owner.child_by_field_name("after")?),
        "call" => {
            let target = owner.child_by_field_name("target")?;
            let kind = source.get(target.byte_range())?;
            if !matches!(kind, "try" | "receive" | "def" | "defp" | "test") {
                return None;
            }
            let clause = if let Some(block) = child(owner, "do_block") {
                child(block, "after_block")?
            } else if kind == "receive" {
                let keys = child(child(owner, "arguments")?, "keywords")?;
                keys.named_children(&mut keys.walk()).find(|p| {
                    p.child_by_field_name("key")
                        .is_some_and(|key| source[key.byte_range()].trim() == "after:")
                })?
            } else {
                return None;
            };
            (kind, clause)
        }
        _ => return None,
    };
    if (site != owner && site != clause) || clause.has_error() {
        return None;
    }
    let mut frame = format!("{kind} :{} after :{}", line(owner), line(clause));
    let action = if kind == "receive" {
        let (timeout, action) = if clause.kind() == "receive_after" {
            (
                clause.child_by_field_name("expr")?,
                clause
                    .child_by_field_name("body")?
                    .child_by_field_name("exprs")?,
            )
        } else {
            let block = clause.child_by_field_name("value").unwrap_or(clause);
            let arm = child(block, "stab_clause")?;
            let body = arm.child_by_field_name("right")?;
            (
                arm.child_by_field_name("left")?,
                body.named_children(&mut body.walk())
                    .find(|c| !c.is_extra())?,
            )
        };
        frame.push_str(&format!(
            " timeout :{} {} ->",
            line(timeout),
            super::show::snippet(timeout, source)
        ));
        action
    } else {
        clause
            .named_children(&mut clause.walk())
            .find(|c| !c.is_extra())?
    };
    frame.push_str(&format!(
        " :{} {}",
        line(action),
        super::show::snippet(action, source)
    ));
    Some(frame)
}

// Expression bodies need no return token. Pair either keyword with its
// own frame, then walk outward without re-entering a running finalizer.
fn paired_finalizers(site: Node<'_>, source: &str, language: FileType) -> Option<String> {
    let is_finally =
        |n: Node<'_>| matches!(n.kind(), "finally_clause" | "finally_block" | "kFinally");
    let first = if is_finally(site) {
        let owner = site.parent()?;
        if owner.start_position().row == site.start_position().row {
            return None;
        }
        owner
    } else {
        site
    };
    let mut frames = Vec::new();
    let mut child = None;
    for node in std::iter::successors(Some(first), Node::parent) {
        match node.kind() {
            "try_expression" | "try" | "try_statement" => {
                if language == FileType::ObjC && node.child(0)?.kind() != "@try" {
                    break;
                }
                if node.has_error() && language != FileType::Pascal {
                    break;
                }
                if let Some(clause) = node
                    .named_children(&mut node.walk())
                    .find(|n| is_finally(*n))
                    && child.is_none_or(|part: Node<'_>| {
                        part != clause
                            && (language != FileType::Pascal
                                || part.start_byte() < clause.start_byte())
                    })
                {
                    // A Delphi directive can split an expression in the protected
                    // body. Require intact delimiters and cleanup statements.
                    if node.has_error() {
                        let protected = node.child_by_field_name("try");
                        if node.children(&mut node.walk()).any(|part| {
                            part.has_error() && (part.is_missing() || Some(part) != protected)
                        }) {
                            break;
                        }
                    }
                    let mut frame = finalizer(node, clause, source, language)?;
                    if node.has_error() {
                        frame.push_str(" partial");
                    }
                    frames.push(frame);
                } else if node == first {
                    return None;
                }
            }
            "assignment" if language == FileType::Julia => {
                let mut lhs = node.named_child(0)?;
                while matches!(
                    lhs.kind(),
                    "typed_expression" | "where_expression" | "parenthesized_expression"
                ) {
                    lhs = lhs.named_child(0)?;
                }
                if lhs.kind() == "call_expression" {
                    break;
                }
            }
            "class_body"
            | "block_literal"
            | "lambda"
            | "do_clause"
            | "arrow_function_expression"
            | "macro_definition"
            | "quote_expression"
            | "quote_statement"
            | "template_body"
            | "closure"
            | "lambda_literal"
            | "lambda_expression"
            | "anonymous_function"
            | "function_definition"
            | "function_declaration"
            | "method_declaration"
            | "ERROR" => break,
            _ => {}
        }
        child = Some(node);
    }
    (!frames.is_empty()).then(|| frames.join(" > "))
}

fn finalizer(
    statement: Node<'_>,
    clause: Node<'_>,
    source: &str,
    language: FileType,
) -> Option<String> {
    let at = |n: Node<'_>| n.start_position().row + 1;
    let mut frame = format!("try :{} finally :{}", at(statement), at(clause));
    let body = if language == FileType::Pascal {
        let mut siblings =
            std::iter::successors(clause.next_named_sibling(), Node::next_named_sibling)
                .filter(|n| !n.is_extra() || n.kind() == "pp");
        let mut next = siblings.next()?;
        if next.kind() == "pp" {
            frame.push_str(&format!(
                " :{} {}",
                at(next),
                super::show::snippet(next, source)
            ));
            next = siblings.next()?;
            if next.kind() != "statements" {
                return Some(format!("{frame} …"));
            }
        }
        match next.kind() {
            "kEnd" => return Some(format!("{frame} empty")),
            "statements" => next,
            _ => return None,
        }
    } else {
        clause
            .child_by_field_name("body")
            .or_else(|| {
                clause
                    .named_children(&mut clause.walk())
                    .find(|n| matches!(n.kind(), "block" | "compound_statement"))
            })
            .or_else(|| matches!(language, FileType::Scala | FileType::Julia).then_some(clause))?
    };
    let mut cursor = body.walk();
    let mut actions = body
        .named_children(&mut cursor)
        .filter(|n| !n.is_extra())
        .filter_map(|mut action| {
            while language == FileType::Kotlin && action.kind() == "annotated_expression" {
                let annotation = action.named_child(0)?;
                let inner = action
                    .named_children(&mut action.walk())
                    .find(|n| !n.is_extra() && n.kind() != "annotation")?;
                // Kotlin's grammar can split @Name("value") at the opening
                // parenthesis. The adjacent argument is not a cleanup action.
                if inner.kind() == "parenthesized_expression"
                    && annotation.end_byte() == inner.start_byte()
                {
                    return None;
                }
                action = inner;
            }
            Some(action)
        })
        .peekable();
    for action in actions.by_ref().take(2) {
        if action.kind() == "if_statement"
            && action.child_by_field_name("alternative").is_none()
            && let Some(block) = action
                .child_by_field_name("consequence")
                .or_else(|| action.child_by_field_name("body"))
            && matches!(
                block.kind(),
                "statement_block" | "block" | "compound_statement"
            )
            && block.named_child_count() == 1
            && let Some(only) = block.named_child(0)
            && only.kind() == "expression_statement"
        {
            frame.push_str(&format!(
                " :{} if {} :{} {}",
                at(action),
                condition(action, source, language)?,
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

fn using_scope(statement: Node<'_>, source: &str) -> Option<String> {
    if statement.has_error() {
        return None;
    }
    let mut cursor = statement.walk();
    let mut tokens = statement.children(&mut cursor).filter(|n| !n.is_extra());
    let first = tokens.next()?;
    let mode = match first.kind() {
        "using" => "using",
        "await" if tokens.next()?.kind() == "using" => "await using",
        _ => return None,
    };
    let resource = tokens.find(|n| n.is_named())?;
    Some(format!(
        "{mode} :{} {}",
        statement.start_position().row + 1,
        super::show::snippet(resource, source)
    ))
}

// Only the statement's own operation counts. A call in a callback has a different frame.
fn script_operation(statement: Node<'_>) -> Option<Node<'_>> {
    let mut value = statement.named_child(0)?;
    if value.kind() == "variable_declarator" {
        if statement.named_child_count() != 1 {
            return None;
        }
        value = value.child_by_field_name("value")?;
    } else if value.kind() == "assignment_expression" {
        value = value.child_by_field_name("right")?;
    }
    matches!(
        value.kind(),
        "call_expression" | "await_expression" | "new_expression"
    )
    .then_some(value)
}

// A method named catch is source evidence only, even when preceded by then.
fn catch_method<'t>(call: Node<'t>, source: &str) -> Option<Node<'t>> {
    if call.kind() != "call_expression"
        || call.has_error()
        || call.child_by_field_name("arguments")?.kind() != "arguments"
    {
        return None;
    }
    let member = call.child_by_field_name("function")?;
    let property = member.child_by_field_name("property")?;
    (member.kind() == "member_expression" && &source[property.byte_range()] == "catch")
        .then_some(property)
}

fn catch_choice<'t>(site: Node<'t>, source: &str) -> Option<[Node<'t>; 3]> {
    let choice = site.named_child(0)?;
    if choice.kind() != "ternary_expression" {
        return None;
    }
    let yes = choice.child_by_field_name("consequence")?;
    let no = choice.child_by_field_name("alternative")?;
    catch_method(yes, source).or_else(|| catch_method(no, source))?;
    Some([choice.child_by_field_name("condition")?, yes, no])
}

fn append_handler(detail: &mut String, clause: Node<'_>, source: &str) -> Option<()> {
    let body = clause.child_by_field_name("body")?;
    detail.push_str(" > ");
    detail.push_str(&super::show::abbreviated(
        source[clause.start_byte()..body.start_byte()].trim_end(),
    ));
    let mut cursor = body.walk();
    if let Some(first) = body
        .named_children(&mut cursor)
        .find(|child| !child.is_extra())
    {
        // Bound the excerpt without traversing the rest of a long handler.
        let text = source[first.start_byte()..body.end_byte()].strip_suffix('}')?;
        super::show::source_lines(
            detail,
            text.trim_end(),
            first.start_position().row as u32 + 1,
        );
    } else {
        detail.push_str(" empty");
    }
    Some(())
}

fn exit_scope(site: Node<'_>, source: &str, language: FileType) -> Option<String> {
    let script = matches!(language, FileType::JavaScript | FileType::TypeScript);
    let operation = if script
        && matches!(
            site.kind(),
            "expression_statement" | "lexical_declaration" | "variable_declaration"
        ) {
        Some(script_operation(site)?)
    } else {
        None
    };
    let catch_call = if site.kind() == "property_identifier" {
        let call = site.parent()?.parent()?;
        if catch_method(call, source)? != site {
            return None;
        }
        Some(call)
    } else {
        None
    };
    let choice = if script && site.kind() == "return_statement" {
        catch_choice(site, source)
    } else {
        None
    };
    let mut handler = None;
    let mut in_catch = false;
    let mut node = site;
    let mut scopes = Vec::new();
    let mut guards = Vec::new();
    let at = |n: Node<'_>| n.start_position().row + 1;
    while let Some(parent) = node.parent() {
        match parent.kind() {
            kind if callable(kind) => break,
            "function_body" if language == FileType::Dart => break,
            "lambda_expression"
            | "anonymous_function"
            | "function_definition"
            | "anonymous_method_expression"
            | "local_function_statement"
            | "method_declaration"
            | "constructor_declaration"
            | "class_body" => break,
            "class_static_block" | "internal_module" | "ERROR" => return None,
            "using_statement" if parent.child_by_field_name("body") == Some(node) => {
                scopes.push(using_scope(parent, source)?);
            }
            "block" | "switch_section" if language == FileType::CSharp => {
                for prior in
                    std::iter::successors(node.prev_named_sibling(), Node::prev_named_sibling)
                {
                    if prior.kind() == "local_declaration_statement"
                        && let Some(scope) = using_scope(prior, source)
                    {
                        scopes.push(scope);
                    }
                }
            }
            "try_statement" | "try_with_resources_statement" => {
                if parent.has_error() {
                    return None;
                }
                let protected = parent.child_by_field_name("body") == Some(node);
                if protected && let Some(resources) = parent.child_by_field_name("resources") {
                    // Closing precedes catch and finally. Neither arm owns these resources.
                    let start = scopes.len();
                    for resource in resources
                        .named_children(&mut resources.walk())
                        .filter(|n| n.kind() == "resource")
                    {
                        scopes.push(format!(
                            "try :{} resource :{} {}",
                            at(parent),
                            at(resource),
                            super::show::snippet(resource, source)
                        ));
                    }
                    scopes[start..].reverse();
                }
                let handlers = guards.len();
                // Dart places each optional type, catch header and block side by side.
                let mut dart_handler = None;
                for clause in parent.children(&mut parent.walk()) {
                    match clause.kind() {
                        "on" | "catch_clause" if language == FileType::Dart => {
                            dart_handler.get_or_insert(at(clause));
                        }
                        "block" if language == FileType::Dart => {
                            if let Some(line) = dart_handler.take() {
                                if protected {
                                    guards.push(format!(" handler :{line}"));
                                } else if clause == node {
                                    guards.push(format!(" catch :{line}"));
                                }
                            }
                        }
                        "catch_clause" if protected => {
                            if script && handler.is_none() {
                                handler = Some(clause);
                            }
                            guards.push(format!(" handler :{}", at(clause)))
                        }
                        "finally_clause" if clause != node => {
                            scopes.push(finalizer(parent, clause, source, language)?)
                        }
                        _ => {}
                    }
                }
                guards[handlers..].reverse();
            }
            "catch_clause" => {
                in_catch = script;
                guards.push(format!(" catch :{}", at(parent)));
            }
            "ternary_expression"
                if catch_call.is_some()
                    && parent.child_by_field_name("condition") != Some(node) =>
            {
                let branch = if parent.child_by_field_name("alternative") == Some(node) {
                    "unless"
                } else {
                    "if"
                };
                guards.push(format!(
                    " {branch} :{} {}",
                    at(parent),
                    condition(parent, source, language)?
                ));
            }
            "if_statement"
                if language == FileType::Dart
                    && parent.child_by_field_name("consequence") != Some(node)
                    && parent.child_by_field_name("alternative") != Some(node) => {}
            // A Java switch expression can throw while evaluating the test itself.
            "if_statement" | "else_if_clause"
                if parent.child_by_field_name("condition") == Some(node) => {}
            "if_statement" | "else_if_clause" => {
                let branch = if language == FileType::Php
                    && matches!(node.kind(), "else_clause" | "else_if_clause")
                {
                    // PHP's elseif arms are siblings. Each earlier test must have failed.
                    for prior in
                        std::iter::successors(node.prev_named_sibling(), Node::prev_named_sibling)
                            .filter(|n| n.kind() == "else_if_clause")
                    {
                        let test = prior.child_by_field_name("condition")?;
                        guards.push(format!(
                            " unless :{} {}",
                            at(prior),
                            super::show::snippet(test, source)
                        ));
                    }
                    "unless"
                } else if parent.child_by_field_name("alternative") == Some(node) {
                    "unless"
                } else {
                    "if"
                };
                guards.push(format!(
                    " {branch} :{} {}",
                    at(parent),
                    condition(parent, source, language)?
                ));
            }
            _ => {}
        }
        node = parent;
    }
    let witness = handler.is_some() || in_catch || catch_call.is_some() || choice.is_some();
    if site.has_error() || (!witness && (scopes.is_empty() || operation.is_some())) {
        return None;
    }
    let mut detail = match site.kind() {
        "property_identifier" => "call",
        "return_statement" => "return",
        "throw_statement" | "throw_expression" => "throw",
        "rethrow_statement" => "rethrow",
        _ => "statement",
    }
    .to_owned();
    // An await in a callback cannot establish that the outer operand is awaited.
    let mut operand = site;
    if operation
        .is_some_and(|value| value.kind() == "await_expression" && value.parent() != Some(site))
    {
        detail.push_str(" await");
    }
    while let Some(child) = operand
        .named_children(&mut operand.walk())
        .find(|n| n.kind() != "comment")
    {
        if child.kind() == "await_expression"
            || (language == FileType::Dart
                && child.kind() == "unary_expression"
                && child
                    .named_child(0)
                    .is_some_and(|n| n.kind() == "await_expression"))
        {
            detail.push_str(" await");
        }
        if child.kind() != "parenthesized_expression" {
            break;
        }
        operand = child;
    }
    guards.reverse();
    detail.push_str(&guards.concat());
    if !scopes.is_empty() {
        detail.push_str(" | ");
        detail.push_str(&scopes.join(" > "));
    }
    if witness {
        detail.push_str(" |");
        if let Some([test, yes, no]) = choice {
            for (separator, part) in [("", test), (" then", yes), (" else", no)] {
                detail.push_str(separator);
                super::show::source_lines(&mut detail, &source[part.byte_range()], at(part) as u32);
            }
        } else {
            let end = catch_call.unwrap_or(site).end_byte();
            super::show::source_lines(
                &mut detail,
                &source[site.start_byte()..end],
                at(site) as u32,
            );
        }
        if let Some(clause) = handler {
            append_handler(&mut detail, clause, source)?;
        }
    }
    Some(detail)
}

pub(super) fn refusal(branch: Node<'_>) -> Option<Node<'_>> {
    if branch.kind() != "if_statement" || branch.child_by_field_name("alternative").is_some() {
        return None;
    }
    let body = branch.child_by_field_name("consequence")?;
    let mut walk = body.walk();
    let mut children = body.named_children(&mut walk).filter(|n| !n.is_extra());
    let exit = children.next()?;
    (matches!(exit.kind(), "return_statement" | "raise_statement") && children.next().is_none())
        .then_some(exit)
}

pub(super) fn contains_node(result: Node<'_>, matches: impl Fn(Node<'_>) -> bool) -> Option<bool> {
    let mut cursor = result.walk();
    for _ in 0..128 {
        let node = cursor.node();
        if matches(node) {
            return Some(true);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(false);
            }
        }
    }
    None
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
