//! Rust: `pub` visibility, `#[test]` and `#[cfg(test)]` tests, `main` of bin targets, use trees.

use super::Pack;
use crate::domain::facts::{
    CHAIN_QUALIFIER_PREFIX, FLAG_DECLARATION, FLAG_ENTRY, FLAG_RUST_CFG_NOT_UNIX,
    FLAG_RUST_CFG_UNIX, FLAG_TEST, Import, PATTERN_BINDING, QUALIFIER_TEXT_BUDGET,
    STEP_CLOSURE_PARAMETER, STEP_INDEX, STEP_INNER, STEP_ITEM, STEP_TUPLE_PART, SymKind,
    VALUE_CHAIN_STEPS, normalize_space,
};
use crate::domain::filetype::FileType;
use crate::domain::name::Name;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion, is_chain_step};
use tree_sitter::Node;

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Rust,
    language: |_| tree_sitter_rust::LANGUAGE.into(),
    query: include_str!("../queries/rust.scm"),
    hooks: Hooks {
        exported,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(expand_import),
        builtin,
    },
};

/// Prelude names a `use` tree of the project binds to something else (`use crate::{Error, Result}`).
pub fn rebound_builtins(tree: &str) -> impl Iterator<Item = &str> {
    let tree = tree.trim_start_matches("::");
    let standard = ["std::", "core::", "alloc::"]
        .iter()
        .any(|root| tree.starts_with(root));
    let words = tree
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .filter(|word| !word.is_empty());
    words.filter(move |word| {
        let end = word.as_ptr() as usize - tree.as_ptr() as usize + word.len();
        let rest = tree[end..].trim_start();
        !standard && builtin(word) && !rest.starts_with("::") && !rest.starts_with("as ")
    })
}

/// Primitive types, prelude items and standard macros.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "Ok" | "Err"
            | "Some"
            | "None"
            | "Box"
            | "Vec"
            | "String"
            | "Option"
            | "Result"
            | "Self"
            | "println"
            | "print"
            | "eprintln"
            | "eprint"
            | "format"
            | "vec"
            | "assert"
            | "assert_eq"
            | "assert_ne"
            | "debug_assert"
            | "debug_assert_eq"
            | "debug_assert_ne"
            | "panic"
            | "todo"
            | "unimplemented"
            | "unreachable"
            | "write"
            | "writeln"
            | "matches"
            | "dbg"
            | "include_str"
            | "include_bytes"
            | "concat"
            | "env"
            | "option_env"
            | "cfg"
            | "format_args"
            | "drop"
            | "usize"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "f32"
            | "f64"
            | "bool"
            | "char"
            | "str"
            | "Send"
            | "Sync"
            | "Sized"
            | "Copy"
            | "Clone"
            | "Default"
            | "Debug"
            | "PartialEq"
            | "Eq"
            | "Hash"
            | "Ord"
            | "PartialOrd"
            | "From"
            | "Into"
            | "Iterator"
    )
}

/// `pub` items, plus methods of public traits and of trait implementations, which are as
/// visible as the trait.
fn exported(definition: &Definition) -> bool {
    // Enum variants carry no own visibility; they are as visible as their enum.
    // The linker sees a function with a fixed symbol name whatever its visibility.
    definition.text.starts_with("pub ")
        || definition.decorations.contains("no_mangle")
        || definition.decorations.contains("export_name")
        || definition.text.starts_with("pub\n")
        || definition.in_trait_impl
        || matches!(
            definition.parent,
            Some((SymKind::Trait | SymKind::Enum, true))
        )
}

fn flags(definition: &Definition, context: &FileContext) -> u8 {
    let mut flags = 0;
    // A `mod name;` declaration ends at the semicolon; the inline form `mod name { .. }` ends
    // at the closing brace. Resolution treats only the declaration as a file-module link.
    if definition.kind == SymKind::Mod
        && definition.node_kind == "mod_item"
        && definition.text.trim_end().ends_with(';')
    {
        flags |= FLAG_DECLARATION;
    }
    let attributes = definition.decorations;
    let test_entry = attributes.contains("#[test]")
        || attributes.contains("::test]")
        || attributes.contains("#[rstest");
    // The test harness owns benchmarks, but they are not runnable test cases.
    if test_entry || attributes.contains("#[cfg(test)]") || attributes.contains("#[bench]") {
        flags |= FLAG_TEST;
    }
    if test_entry && definition.kind == SymKind::Fn {
        flags |= FLAG_ENTRY;
    }
    let bin = context.path.ends_with("src/main.rs")
        || context.path == "main.rs"
        || context.path.contains("src/bin/")
        || context.path.ends_with("build.rs");
    if definition.kind == SymKind::Fn
        && definition.name == "main"
        && bin
        && definition.inherited == 0
    {
        flags |= FLAG_ENTRY;
    }
    flags
}

pub(in crate::extract) fn platform_cfg_flags(node: Node, source: &[u8]) -> u8 {
    let mut flags = 0;
    let mut current = crate::extract::engine::anchor(node).prev_named_sibling();
    while let Some(sibling) = current {
        let kind = sibling.kind();
        if kind.contains("attribute") {
            if let Ok(attribute) = sibling.utf8_text(source) {
                flags |= platform_family_flag(attribute);
            }
        } else if !kind.contains("comment") {
            break;
        }
        current = sibling.prev_named_sibling();
    }
    flags
}

/// Operating systems of the Unix target family.
const UNIX_TARGET_OS: [&str; 10] = [
    "linux",
    "macos",
    "ios",
    "android",
    "freebsd",
    "netbsd",
    "openbsd",
    "dragonfly",
    "solaris",
    "illumos",
];

/// Classifies a `#[cfg(...)]` attribute by target family: Unix (`unix`, a Unix `target_os`,
/// `target_family = "unix"`) or outside it (`not(unix)`, `windows`, `target_os = "windows"`,
/// `target_family = "windows"` or `"wasm"`). The two families are disjoint, so a relation between
/// opposite gates cannot exist in one build; anything else stays unclassified.
fn platform_family_flag(attribute: &str) -> u8 {
    let compact: String = attribute.chars().filter(|ch| !ch.is_whitespace()).collect();
    let Some(predicate) = compact
        .strip_prefix("#[cfg(")
        .and_then(|rest| rest.strip_suffix(")]"))
    else {
        return 0;
    };
    let value = |key: &str| {
        predicate
            .strip_prefix(key)
            .and_then(|rest| rest.strip_prefix("=\""))
            .and_then(|rest| rest.strip_suffix('"'))
    };
    match predicate {
        "unix" => FLAG_RUST_CFG_UNIX,
        "not(unix)" | "windows" => FLAG_RUST_CFG_NOT_UNIX,
        _ => match (value("target_os"), value("target_family")) {
            (Some(os), _) if UNIX_TARGET_OS.contains(&os) => FLAG_RUST_CFG_UNIX,
            (Some("windows"), _) | (_, Some("windows" | "wasm")) => FLAG_RUST_CFG_NOT_UNIX,
            (_, Some("unix")) => FLAG_RUST_CFG_UNIX,
            _ => 0,
        },
    }
}

/// Expands a use tree (`crate::a::{b::C, d as E, f::*}`) into one import per leaf: `spec` is
/// the path before the leaf, `names` the leaf (`*` for globs), `alias` the `as` name.
fn expand_import(tree: &str, line: u32, reexport: bool) -> Vec<Import> {
    let compact: String = tree.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut imports = Vec::new();
    expand(&compact, &[], line, reexport, &mut imports);
    imports
}

fn expand(tree: &str, prefix: &[String], line: u32, reexport: bool, out: &mut Vec<Import>) {
    let tree = tree.trim().trim_start_matches("::");
    if let Some(open) = tree.find('{') {
        let head = tree[..open].trim_end_matches("::");
        let inner = tree[open + 1..].trim_end().trim_end_matches('}');
        let mut path = prefix.to_vec();
        path.extend(segments(head));
        for item in split_top_level(inner) {
            expand(item, &path, line, reexport, out);
        }
        return;
    }
    let (path_text, alias) = match tree.split_once(" as ") {
        Some((path, alias)) => (path, Some(alias.trim().to_owned())),
        None => (tree, None),
    };
    let mut path = prefix.to_vec();
    path.extend(segments(path_text));
    if path.last().is_some_and(|last| last == "self") {
        path.pop();
    }
    let Some(name) = path.pop() else { return };
    out.push(Import {
        spec: path.join("::").into(),
        alias: alias.map(Name::from),
        names: vec![name.into()],
        line,
        reexport,
        type_only: false,
    });
}

fn segments(path: &str) -> impl Iterator<Item = String> + '_ {
    path.split("::")
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
}

fn split_top_level(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect()
}

/// Binding identity for a tuple-struct pattern: `pattern:PATH#INDEX` plus the match
/// scrutinee (`~EXPR`) when the pattern is the direct arm pattern, so resolution types
/// unqualified variants through the scrutinee. Nested patterns (`Some(Ok(x))`,
/// `A(x) | B(x)`, `if let`) carry no scrutinee: the outer expression never types them.
pub fn variant_pattern_binding(source: &[u8], binding: Node, variant: Node) -> Option<String> {
    let path = normalize_space(variant.utf8_text(source).unwrap_or_default());
    if path.is_empty() {
        return None;
    }
    let mut node = binding;
    let tuple = loop {
        node = node.parent()?;
        match node.kind() {
            "tuple_struct_pattern" => break node,
            "ref_pattern" | "mut_pattern" => {}
            _ => return None,
        }
    };
    let typed = tuple.child_by_field_name("type")?;
    // Fields after `..` are counted from the end of the variant declaration.
    let mut index = None;
    let mut position = 0i64;
    let mut after_rest = false;
    let mut cursor = tuple.walk();
    for child in tuple.children(&mut cursor) {
        let kind = child.kind();
        if matches!(kind, "remaining_field_pattern" | "..") {
            after_rest = true;
            position = 0;
            continue;
        }
        if child.is_extra() || (!child.is_named() && kind != "_") || child.id() == typed.id() {
            continue;
        }
        if child.start_byte() <= binding.start_byte() && binding.end_byte() <= child.end_byte() {
            index = Some(position);
            if !after_rest {
                break;
            }
        }
        position += 1;
    }
    let index = if after_rest {
        index? - position
    } else {
        index?
    };
    let mut coded = format!("{PATTERN_BINDING}{path}#{index}");
    if let Some(scrutinee) = match_scrutinee(tuple) {
        let scrutinee = normalize_space(scrutinee.utf8_text(source).unwrap_or_default());
        if !scrutinee.is_empty() && scrutinee.len() <= 120 {
            coded.push('~');
            coded.push_str(&scrutinee);
        }
    }
    Some(coded)
}

/// The value expression is a control-flow join or a chain on one: `if c {..} else {..}`,
/// `match .. {..}` and their chained forms `if c {..} else {..}.filter(..)` all start with
/// the control-flow head, mirroring the fast path's first-token rule.
fn control_flow_value(value: Node) -> bool {
    if matches!(value.kind(), "if_expression" | "match_expression") {
        return true;
    }
    let mut node = value;
    loop {
        match node.kind() {
            "if_expression" | "match_expression" => return true,
            "call_expression" => {
                let Some(function) = node.child_by_field_name("function") else {
                    return false;
                };
                if function.kind() != "field_expression" {
                    return false;
                }
                let Some(recv) = function.child_by_field_name("value") else {
                    return false;
                };
                node = recv;
            }
            "field_expression" => {
                let Some(recv) = node.child_by_field_name("value") else {
                    return false;
                };
                node = recv;
            }
            "try_expression" | "await_expression" => {
                let mut walker = node.walk();
                let Some(child) = node.named_children(&mut walker).next() else {
                    return false;
                };
                node = child;
            }
            _ => return false,
        }
    }
}

/// `Options { level, ..Default::default() }` calls `Options::default`: the name of the struct
/// behind the path `Default` of such a call.
pub fn updated_struct<'t>(path: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
    // Climbing a tree costs its depth: only this one word is worth it.
    if path.utf8_text(source) != Ok("Default") {
        return None;
    }
    let call = path.parent()?.parent()?;
    let base = call.parent()?;
    let written = call.utf8_text(source).ok()?;
    if base.kind() != "base_field_initializer" || normalize_space(written) != "Default::default()" {
        return None;
    }
    let owner = base.parent()?.parent()?.child_by_field_name("name")?;
    let owner = if owner.kind() == "generic_type_with_turbofish" {
        owner.child_by_field_name("type")?
    } else {
        owner
    };
    (!owner.utf8_text(source).ok()?.starts_with("::")).then_some(owner)
}

/// Chain of the first branch of an `if` or `match` whose value is one: `match found { Some(x) => x,
/// None => return }` continues the chain of `found`.
fn branch_chain(value: Node, source: &[u8]) -> Option<String> {
    if value.kind() == "match_expression" {
        let body = value.child_by_field_name("body")?;
        let mut walker = body.walk();
        return body
            .named_children(&mut walker)
            .filter(|arm| arm.kind() == "match_arm")
            .find_map(|arm| {
                // The guard behind the pattern binds nothing.
                let pattern = arm.child_by_field_name("pattern")?.named_child(0);
                branch_value(pattern, arm.child_by_field_name("value")?, source)
            });
    }
    let mut branch = value;
    while branch.kind() == "if_expression" {
        let condition = branch.child_by_field_name("condition");
        let consequence = branch.child_by_field_name("consequence")?;
        if let Some(chain) = branch_value(condition, consequence, source) {
            return Some(chain);
        }
        let alternative = branch.child_by_field_name("alternative")?;
        let mut walker = alternative.walk();
        branch = alternative
            .named_children(&mut walker)
            .find(|child| !child.is_extra())?;
    }
    (branch.kind() == "block")
        .then(|| branch_value(None, branch, source))
        .flatten()
}

fn branch_value(pattern: Option<Node>, value: Node, source: &[u8]) -> Option<String> {
    let value = if value.kind() == "block" {
        let mut walker = value.walk();
        let mut inner = value
            .named_children(&mut walker)
            .filter(|child| !child.is_extra());
        inner.next().filter(|_| inner.next().is_none())?
    } else {
        value
    };
    let chain = crate::extract::engine::rust_value_chain(value, source)?;
    let (name, rest) = branch_head(&chain)?;
    let Some(pattern) = pattern.filter(|_| !name.is_empty()) else {
        return Some(chain);
    };
    let mut named = false;
    let mut bound = None;
    let mut open = vec![pattern];
    while let Some(node) = open.pop() {
        if node.child_count() > 0 {
            let mut walker = node.walk();
            open.extend(node.children(&mut walker));
        } else if node.utf8_text(source) == Ok(name) {
            named = true;
            // The last one is what the value sees; the walk meets it first.
            if bound.is_none() {
                bound = match pattern_source(node, source) {
                    PatternSource::Unknown => None,
                    found => Some(found),
                };
            }
        }
    }
    match bound {
        // `found => found.name()` renames the value.
        Some(PatternSource::Chain(bound)) => continued(&bound, rest),
        Some(_) => None,
        None => (!named).then_some(chain),
    }
}

/// Name of the variable a branch value starts with, empty for any other start, and the steps
/// behind it. `Some(x)` and `None` name no type of their own.
pub fn branch_head(chain: &str) -> Option<(&str, &str)> {
    let steps = chain.strip_prefix(CHAIN_QUALIFIER_PREFIX)?;
    let head = steps.split([',', '?']).next()?;
    if matches!(head, "Some()" | "Ok()" | "Err()" | "None") {
        return None;
    }
    if head == "self" || head.contains(['(', ':']) {
        return Some(("", steps));
    }
    Some(steps.split_at(head.len()))
}

/// The chain of a variable with the steps of the value that starts with it.
pub fn continued(bound: &str, rest: &str) -> Option<String> {
    bound
        .starts_with(CHAIN_QUALIFIER_PREFIX)
        .then(|| format!("{bound}{rest}"))
}

/// The only expression of `unsafe { .. }`.
fn unsafe_value(block: Node) -> Option<Node> {
    let mut walker = block.walk();
    let body = block
        .named_children(&mut walker)
        .find(|child| child.kind() == "block")?;
    let mut walker = body.walk();
    let mut inner = body
        .named_children(&mut walker)
        .filter(|child| !child.is_extra());
    inner.next().filter(|_| inner.next().is_none())
}

/// Recorded chain of the value a `let` or `for` gives its plain variable.
pub fn value_binding(statement: Node, value: Node, source: &[u8]) -> Option<String> {
    if statement.kind() != "for_expression" && control_flow_value(value) {
        // Every branch of a control-flow value has its type. Without a readable one the value is
        // no evidence of anything external either.
        return Some(branch_chain(value, source).unwrap_or_else(|| PATTERN_BINDING.to_owned()));
    }
    if value.kind() == "unsafe_block" {
        return crate::extract::engine::rust_value_chain(unsafe_value(value)?, source)
            .filter(|chain| chain.contains('('));
    }
    let chain = crate::extract::engine::rust_value_chain(value, source)?;
    if statement.kind() == "for_expression" {
        return Some(format!("{chain},{STEP_ITEM}"));
    }
    // A call alone is recorded as a call result, a path names an item and no variable.
    let first = chain.strip_prefix(CHAIN_QUALIFIER_PREFIX)?;
    (first.contains(',') || !first.contains(['(', ':'])).then_some(chain)
}

/// Binding of a name inside a tuple, slice, field or reference pattern or of an untyped closure parameter.
/// A local of unknown type still hides outer variables of its name.
pub fn pattern_binding(name: Node, source: &[u8]) -> Option<String> {
    match pattern_source(name, source) {
        PatternSource::Chain(chain) => Some(chain),
        PatternSource::Local => Some(PATTERN_BINDING.to_owned()),
        PatternSource::Unknown => None,
    }
}

/// Binding of `x` in `Some(x)` or `Ok(x)` when the value of the pattern is a recorded chain.
pub fn wrapped_pattern_binding(name: Node, source: &[u8]) -> Option<String> {
    match pattern_source(name, source) {
        PatternSource::Chain(chain) if chain.ends_with(STEP_INNER) => Some(chain),
        _ => None,
    }
}

enum PatternSource {
    Chain(String),
    Local,
    Unknown,
}

/// Method that the operator token `operator` of `expression` calls on `operand`. A number on the
/// right belongs to arithmetic of the language, a long operand to no variable or field.
pub fn operator_call(
    expression: Node,
    operator: Node,
    operand: Node,
    source: &[u8],
) -> Option<&'static str> {
    let number = expression
        .child_by_field_name("right")
        .is_some_and(|right| matches!(right.kind(), "integer_literal" | "float_literal"));
    if number
        || operand.end_byte() - operand.start_byte() > crate::domain::facts::QUALIFIER_TEXT_BUDGET
    {
        return None;
    }
    crate::domain::rust_text::operator_method(operator.utf8_text(source).ok()?)
}

/// Walks from a pattern name to the value its pattern takes apart, collecting the steps between.
fn pattern_source(name: Node, source: &[u8]) -> PatternSource {
    // `None => ..` and `FIRST => ..` name a value instead of binding one.
    if name
        .parent()
        .is_some_and(|parent| parent.kind() == "match_pattern")
        && source[name.start_byte()].is_ascii_uppercase()
    {
        return PatternSource::Unknown;
    }
    let mut steps: Vec<String> = Vec::new();
    let mut known = true;
    let mut node = name;
    while let Some(parent) = node.parent() {
        let value = match parent.kind() {
            "ref_pattern" | "mut_pattern" | "reference_pattern" | "match_pattern" => None,
            "tuple_pattern" => {
                match pattern_position(parent, node, None) {
                    Some(position) => steps.push(format!("{STEP_TUPLE_PART}{position}")),
                    None => known = false,
                }
                None
            }
            "slice_pattern" => {
                steps.push(STEP_ITEM.to_owned());
                None
            }
            "tuple_struct_pattern" => {
                let variant = parent.child_by_field_name("type");
                let wrapped = variant.is_some_and(|variant| {
                    matches!(variant.utf8_text(source), Ok("Some" | "Ok"))
                        && pattern_position(parent, node, Some(variant)) == Some(0)
                });
                if wrapped {
                    steps.push(STEP_INNER.to_owned());
                } else {
                    known = false;
                }
                None
            }
            "let_condition" | "let_declaration" => {
                if parent
                    .child_by_field_name("pattern")
                    .is_none_or(|pattern| pattern.id() != node.id())
                {
                    return PatternSource::Unknown;
                }
                let value = parent.child_by_field_name("value");
                // `let (low, high);` declares both, the value follows.
                if value.is_none() || parent.child_by_field_name("type").is_some() {
                    return PatternSource::Local;
                }
                value
            }
            "match_arm" => parent
                .parent()
                .and_then(|block| block.parent())
                .and_then(|matched| matched.child_by_field_name("value")),
            "for_expression" => {
                steps.push(STEP_ITEM.to_owned());
                parent.child_by_field_name("value")
            }
            "closure_parameters" => {
                return closure_parameter_chain(parent, node, source)
                    .filter(|_| known)
                    .and_then(|chain| join_steps(chain, &steps))
                    .map_or(PatternSource::Local, PatternSource::Chain);
            }
            "or_pattern" => {
                known = false;
                None
            }
            _ => {
                known = false;
                if !parent.kind().ends_with("_pattern") {
                    return PatternSource::Unknown;
                }
                None
            }
        };
        if let Some(value) = value {
            let part = tuple_part(value, &mut steps);
            let chain = || {
                crate::extract::engine::rust_value_chain(part, source).or_else(|| {
                    (parent.kind() == "let_declaration" && part.id() == value.id())
                        .then(|| branch_chain(value, source))
                        .flatten()
                })
            };
            return known
                .then(chain)
                .flatten()
                .and_then(|chain| join_steps(chain, &steps))
                .map_or(PatternSource::Local, PatternSource::Chain);
        }
        node = parent;
    }
    PatternSource::Unknown
}

/// The value `a` that `x` takes from `(x, y) = (a, b)`; the steps into the tuple are done then.
fn tuple_part<'tree>(mut value: Node<'tree>, steps: &mut Vec<String>) -> Node<'tree> {
    while value.kind() == "tuple_expression" {
        let position = steps
            .last()
            .and_then(|step| step.strip_prefix(STEP_TUPLE_PART))
            .and_then(|position| position.parse::<usize>().ok());
        let mut cursor = value.walk();
        let part = position.and_then(|position| {
            value
                .named_children(&mut cursor)
                .filter(|child| !child.is_extra())
                .nth(position)
        });
        let Some(part) = part else { break };
        value = part;
        steps.pop();
    }
    value
}

/// `chain` followed by the steps collected from the name outwards.
fn join_steps(mut chain: String, steps: &[String]) -> Option<String> {
    for step in steps.iter().rev() {
        chain.push(',');
        chain.push_str(step);
    }
    Some(chain)
}

/// Zero-based place of `element` among the parts of a pattern; unknown behind `..`.
fn pattern_position(pattern: Node, element: Node, skipped: Option<Node>) -> Option<usize> {
    let mut position = 0;
    let mut cursor = pattern.walk();
    for child in pattern.children(&mut cursor) {
        if child.id() == element.id() {
            return Some(position);
        }
        if matches!(child.kind(), "remaining_field_pattern" | "..") {
            return None;
        }
        if child.is_extra()
            || (!child.is_named() && child.kind() != "_")
            || child.kind() == "attribute_item"
            || skipped.is_some_and(|skipped| skipped.id() == child.id())
        {
            continue;
        }
        position += 1;
    }
    None
}

/// Keep the common first callback compact. Later arguments need an independent slot.
pub(crate) fn closure_binding(chain: &str, argument: usize, parameter: usize) -> String {
    if argument == 0 {
        format!("{chain},{STEP_CLOSURE_PARAMETER}{parameter}")
    } else {
        format!("{chain},{STEP_CLOSURE_PARAMETER}{argument}:{parameter}")
    }
}

/// The argument index selects the closure, its parameter index selects the binding.
fn closure_parameter_chain(parameters: Node, element: Node, source: &[u8]) -> Option<String> {
    let closure = parameters.parent()?;
    let head = closure.utf8_text(source).ok()?;
    if !(head.starts_with('|')
        || head
            .strip_prefix("move")
            .is_some_and(|rest| rest.trim_start().starts_with('|')))
    {
        return None;
    }
    let closure = crate::extract::bindings::whole_closure(closure);
    let arguments = closure.parent().filter(|node| node.kind() == "arguments")?;
    let call = arguments
        .parent()
        .filter(|node| node.kind() == "call_expression")?;
    if call.child_by_field_name("function").is_none_or(|function| {
        !matches!(function.kind(), "field_expression" | "generic_function")
            || function.kind() == "generic_function"
                && function
                    .child_by_field_name("function")
                    .is_none_or(|inner| inner.kind() != "field_expression")
    }) {
        return None;
    }
    let argument = pattern_position(arguments, closure, None)?;
    let position = pattern_position(parameters, element, None)?;
    let mut chain = crate::extract::engine::rust_value_chain(call, source)?;
    // The closure itself says nothing about its parameter.
    let open = chain.rfind(',').map_or(0, |last| last + 1);
    let open = open + chain[open..].find('(')? + 1;
    chain.truncate(open);
    chain.push(')');
    Some(closure_binding(&chain, argument, position))
}

/// Steps of a macro receiver, collected from the last one to the head.
#[derive(Default)]
pub struct MacroSteps {
    steps: Vec<(String, bool, usize)>,
    /// `?` marks read before the step they follow.
    pub tries: usize,
}

impl MacroSteps {
    fn push(&mut self, name: String, call: bool) -> Option<()> {
        if self.steps.len() >= VALUE_CHAIN_STEPS {
            return None;
        }
        self.steps
            .push((name, call, std::mem::take(&mut self.tries)));
        Some(())
    }

    /// `[..]` behind a value: an element, or the value again for a range.
    pub fn index(&mut self, range: bool) -> Option<()> {
        if range {
            return Some(());
        }
        self.push(STEP_INDEX.to_owned(), false)
    }

    pub fn member(&mut self, name: String, call: bool) -> Option<()> {
        // `.await` gives the value the future resolves to.
        if name == "await" && !call {
            return Some(());
        }
        self.push(name, call)
    }

    pub fn finish(self) -> Option<String> {
        let mut steps = self.steps;
        steps.reverse();
        let head = &steps.first()?.0;
        if head == STEP_INDEX || steps.iter().any(|(name, _, _)| !is_chain_step(name)) {
            return None;
        }
        let plain = steps
            .iter()
            .all(|(name, call, tries)| !call && *tries == 0 && name != STEP_INDEX);
        if plain {
            let names: Vec<&str> = steps.iter().map(|(name, _, _)| name.as_str()).collect();
            let text = names.join(".");
            if text.len() <= QUALIFIER_TEXT_BUDGET {
                return Some(text);
            }
        }
        let mut tagged = String::from(CHAIN_QUALIFIER_PREFIX);
        for (index, (name, call, tries)) in steps.iter().enumerate() {
            if index > 0 {
                tagged.push(',');
            }
            tagged.push_str(name);
            if *call {
                tagged.push_str("()");
            }
            tagged.extend(std::iter::repeat_n('?', *tries));
        }
        Some(tagged)
    }
}

/// Longest closure parameter list read from macro tokens.
pub const MACRO_PARAMETER_TOKENS: usize = 64;

/// Whether an identifier in macro tokens names a type by the naming convention.
pub fn names_type(text: &str) -> bool {
    text != "Self" && text.starts_with(|ch: char| ch.is_ascii_uppercase())
}

/// Whether an identifier of the syntax tree stands for a value: no declared or bound name, no
/// called function, no part of a path, `use` line, macro or attribute.
pub fn names_value(node: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    let field = |name: &str| parent.child_by_field_name(name).map(|child| child.id());
    match parent.kind() {
        "scoped_identifier"
        | "scoped_type_identifier"
        | "scoped_use_list"
        | "use_list"
        | "use_as_clause"
        | "use_wildcard"
        | "use_declaration"
        | "extern_crate_declaration"
        | "macro_invocation"
        | "attribute"
        | "token_tree"
        | "token_tree_pattern"
        | "token_repetition"
        | "token_repetition_pattern"
        | "token_binding_pattern"
        | "lifetime"
        | "label"
        | "mut_pattern"
        | "ref_pattern" => false,
        // `let mut H = 1`, `mut H: [u32; 8]`
        "let_declaration" | "parameter"
            if field("pattern") == Some(node.id())
                && node
                    .prev_named_sibling()
                    .is_some_and(|before| before.kind() == "mutable_specifier") =>
        {
            false
        }
        "call_expression" => field("function") != Some(node.id()),
        "generic_function" => parent.parent().is_none_or(|call| {
            call.kind() != "call_expression"
                || call.child_by_field_name("function").map(|child| child.id()) != Some(parent.id())
        }),
        "captured_pattern" => parent.named_child(0).map(|child| child.id()) != Some(node.id()),
        _ => field("name") != Some(node.id()),
    }
}

/// Keywords whose following name and `{` declare an item instead of using a type.
pub const MACRO_DECLARATIONS: [&str; 5] = ["struct", "enum", "trait", "impl", "mod"];

/// Scrutinee of the `match` whose arm directly holds `tuple`, if that chain is exact.
fn match_scrutinee(tuple: Node) -> Option<Node> {
    let arm_pattern = tuple.parent()?;
    if arm_pattern.kind() != "match_pattern" {
        return None;
    }
    let arm = arm_pattern.parent()?;
    if arm.kind() != "match_arm" || arm.child_by_field_name("pattern")?.id() != arm_pattern.id() {
        return None;
    }
    let block = arm.parent()?;
    if block.kind() != "match_block" {
        return None;
    }
    let matched = block.parent()?;
    if matched.kind() != "match_expression" {
        return None;
    }
    matched.child_by_field_name("value")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn imports(tree: &str) -> Vec<(String, String, Option<String>)> {
        expand_import(tree, 1, false)
            .into_iter()
            .map(|import| {
                (
                    import.spec.to_string(),
                    import
                        .names
                        .iter()
                        .map(|name| name.as_str())
                        .collect::<Vec<_>>()
                        .join(","),
                    import.alias.map(|alias| alias.to_string()),
                )
            })
            .collect()
    }

    fn row(spec: &str, name: &str, alias: Option<&str>) -> (String, String, Option<String>) {
        (spec.to_owned(), name.to_owned(), alias.map(str::to_owned))
    }

    #[test]
    fn platform_gates_classify_by_target_family() {
        for unix in [
            "#[cfg(unix)]",
            "#[cfg( unix )]",
            "#[cfg(target_os = \"macos\")]",
            "#[cfg(target_os=\"linux\")]",
            "#[cfg(target_family = \"unix\")]",
        ] {
            assert_eq!(platform_family_flag(unix), FLAG_RUST_CFG_UNIX, "{unix}");
        }
        for other in [
            "#[cfg(not(unix))]",
            "#[cfg(windows)]",
            "#[cfg(target_os = \"windows\")]",
            "#[cfg(target_family = \"wasm\")]",
        ] {
            assert_eq!(
                platform_family_flag(other),
                FLAG_RUST_CFG_NOT_UNIX,
                "{other}"
            );
        }
        for unknown in [
            "#[cfg(not(windows))]",
            "#[cfg(test)]",
            "#[cfg(any(unix, windows))]",
            "#[cfg(target_os = \"none\")]",
            "#[derive(Debug)]",
        ] {
            assert_eq!(platform_family_flag(unknown), 0, "{unknown}");
        }
    }

    #[test]
    fn use_trees_expand_to_leaves() {
        assert_eq!(imports("std::io"), [row("std", "io", None)]);
        assert_eq!(
            imports("crate::a::{b::C, d as E, f::*, self}"),
            [
                row("crate::a::b", "C", None),
                row("crate::a", "d", Some("E")),
                row("crate::a::f", "*", None),
                row("crate", "a", None),
            ]
        );
        assert_eq!(
            imports("super::{x::{y, z}, w}"),
            [
                row("super::x", "y", None),
                row("super::x", "z", None),
                row("super", "w", None)
            ]
        );
        assert_eq!(imports("serde"), [row("", "serde", None)]);
    }
}
