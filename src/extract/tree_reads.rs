//! Reads of constants and variables in languages without a fast path: one pass over the syntax
//! tree gives every name its role, `value_reads` decides which of them read a constant.

use super::constant_reads::{Reader, Role};
use super::engine::{Parsed, PostParse};
use crate::domain::facts::SymKind;
use crate::domain::filetype::FileType;
use crate::domain::hash::FastMap;
use tree_sitter::Node;

/// The pass of a language, or `None` when another pass covers it.
pub(super) fn hook(file_type: FileType) -> Option<PostParse> {
    let hook: PostParse = match file_type {
        FileType::OCaml => add::<{ FileType::OCaml as u8 }>,
        FileType::Pascal => add::<{ FileType::Pascal as u8 }>,
        FileType::VbNet => add::<{ FileType::VbNet as u8 }>,
        FileType::ObjC => add::<{ FileType::ObjC as u8 }>,
        FileType::Lisp => add::<{ FileType::Lisp as u8 }>,
        FileType::Lua => add::<{ FileType::Lua as u8 }>,
        FileType::Zig => add::<{ FileType::Zig as u8 }>,
        FileType::R => add::<{ FileType::R as u8 }>,
        FileType::Fortran => add::<{ FileType::Fortran as u8 }>,
        FileType::PowerShell => add::<{ FileType::PowerShell as u8 }>,
        _ => return None,
    };
    Some(hook)
}

/// A name in the tree with the part it plays in its parent.
struct Place<'t, 'a> {
    node: Node<'t>,
    kind: &'t str,
    text: &'a str,
    parent: Node<'t>,
    parent_kind: &'t str,
    field: &'t str,
    /// From the root down to the parent.
    ancestors: &'a [Node<'t>],
}

impl Place<'_, '_> {
    fn inside(&self, kind: &str) -> bool {
        self.ancestors.iter().any(|node| node.kind() == kind)
    }
}

enum Use {
    Name(Role),
    /// A member with its owner in front: `Limits.MAX`.
    Member(std::ops::Range<usize>),
}

const OTHER: Use = Use::Name(Role::Other);
const READ: Use = Use::Name(Role::Read);
const DECLARED: Use = Use::Name(Role::Declared);

fn add<const FILE_TYPE: u8>(source: &[u8], root: Node, parsed: &mut Parsed, _: bool) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    if parsed.incomplete {
        return;
    }
    let is = |file_type: FileType| FILE_TYPE == file_type as u8;
    let folds_case = is(FileType::Pascal)
        || is(FileType::VbNet)
        || is(FileType::Lisp)
        || is(FileType::Fortran)
        || is(FileType::PowerShell);
    let role: fn(&Place) -> Use = if is(FileType::OCaml) {
        ocaml
    } else if is(FileType::Pascal) {
        pascal
    } else if is(FileType::VbNet) {
        vbnet
    } else if is(FileType::ObjC) {
        objc
    } else if is(FileType::Lua) {
        lua
    } else if is(FileType::Zig) {
        zig
    } else if is(FileType::R) {
        r
    } else if is(FileType::Fortran) {
        fortran
    } else if is(FileType::PowerShell) {
        powershell
    } else {
        lisp
    };
    let (spans, facts) = (&parsed.spans, &mut parsed.facts);
    for language in [FileType::OCaml, FileType::Lua, FileType::PowerShell] {
        if is(language) {
            super::declared_names::add(language, source, spans, facts);
        }
    }
    #[cfg(any(feature = "lang-objc", feature = "lang-vbnet"))]
    for language in [FileType::VbNet, FileType::ObjC] {
        if is(language) {
            super::declared_parts::add_from_declarations(language, text, spans, facts);
        }
    }
    let facts = &parsed.facts;
    // A read takes the spelling of its declaration in languages that ignore case.
    let spellings: FastMap<String, &str> = facts
        .symbols
        .iter()
        .filter(|symbol| folds_case && matches!(symbol.kind(), SymKind::Var | SymKind::Const))
        .map(|symbol| (symbol.name.to_ascii_lowercase(), symbol.name.as_str()))
        .collect();
    let mut reader = Reader::new(&parsed.spans, facts);
    let mut cursor = root.walk();
    let mut ancestors: Vec<Node> = Vec::new();
    loop {
        let node = cursor.node();
        if node.child_count() == 0
            && node.is_named()
            && let Some(&parent) = ancestors.last()
        {
            let mut word = &text[node.byte_range()];
            let mut start = node.start_byte();
            if is(FileType::PowerShell) {
                // The grammar takes `0..$limit` for the name of a command.
                if node.kind() == "command_name"
                    && let Some((low, high)) = word.split_once("..")
                {
                    start += low.len() + 2;
                    word = high;
                }
                word = powershell_variable(word).unwrap_or_default();
            }
            if !spellings.is_empty()
                && let Some(spelling) = spellings.get(&word.to_ascii_lowercase())
            {
                word = spelling;
            }
            if reader.matters(word) {
                let place = Place {
                    node,
                    kind: node.kind(),
                    text: &text[node.byte_range()],
                    parent,
                    parent_kind: parent.kind(),
                    field: cursor.field_name().unwrap_or_default(),
                    ancestors: &ancestors,
                };
                let start = start as u32;
                let line = node.start_position().row as u32 + 1;
                match role(&place) {
                    Use::Name(role) => reader.note(role, start, word, line),
                    Use::Member(owner) => {
                        reader.member(&text[owner], word, start, line);
                    }
                }
            }
        }
        // A broken part of the tree proves nothing about its names.
        if !node.is_error() && cursor.goto_first_child() {
            ancestors.push(node);
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                let found = reader.finish(facts, false);
                found.apply(&mut parsed.facts);
                return;
            }
            ancestors.pop();
        }
    }
}

/// The owner in front of a member when it is a single name.
fn member(place: &Place, field: &str, name: &str) -> Use {
    match place.parent.child_by_field_name(field) {
        Some(owner) if owner.kind() == name => Use::Member(owner.byte_range()),
        _ => OTHER,
    }
}

fn ocaml(place: &Place) -> Use {
    match (place.kind, place.parent_kind) {
        ("value_name", "value_path") => match place.parent.named_child(0) {
            Some(path) if path.kind() == "module_path" => Use::Member(path.byte_range()),
            _ => READ,
        },
        ("value_name" | "value_pattern", _) => DECLARED,
        // `{ limit }` binds in a pattern and reads in an expression.
        ("field_name", "field_path") => match place.parent.parent() {
            Some(field) if field.child_by_field_name("pattern").is_some() => OTHER,
            Some(field) if field.child_by_field_name("body").is_some() => OTHER,
            Some(field) if field.kind() == "field_pattern" => DECLARED,
            Some(field) if field.kind() == "field_expression" => READ,
            _ => OTHER,
        },
        // `~limit` in a declaration and in a call.
        ("label_name", "parameter") if place.parent.child_by_field_name("pattern").is_none() => {
            DECLARED
        }
        ("label_name", "labeled_argument") => {
            if place.parent.child_by_field_name("expression").is_none() {
                READ
            } else {
                Use::Name(Role::Label)
            }
        }
        _ => OTHER,
    }
}

fn pascal(place: &Place) -> Use {
    if place.kind != "identifier" {
        return OTHER;
    }
    match (place.parent_kind, place.field) {
        ("varAssignDef", _) => DECLARED,
        (parent, "name") if parent.starts_with("decl") => DECLARED,
        ("exprDot", "rhs") => member(place, "lhs", "identifier"),
        ("exprCall" | "exprTpl" | "typerefTpl" | "genericTpl", "entity")
        | ("declProp", "getter" | "setter" | "name")
        | ("genericDot" | "typeref" | "moduleName" | "goto" | "label" | "statement", _)
        | ("inherited" | "declLabels" | "declLabel" | "declExports" | "ERROR", _) => OTHER,
        _ => READ,
    }
}

fn vbnet(place: &Place) -> Use {
    if place.kind != "identifier" {
        return OTHER;
    }
    match (place.parent_kind, place.field) {
        ("expression" | "left_hand_side", _) => READ,
        ("member_access", "member") => match place.parent.child_by_field_name("object") {
            Some(object)
                if object
                    .named_child(0)
                    .is_some_and(|name| name.kind() == "identifier") =>
            {
                Use::Member(object.byte_range())
            }
            _ => OTHER,
        },
        // The grammar takes the type argument of `Implements IRecipient(Of Message)` and of
        // `) As (Date, List(Of Message))` for a declared name.
        ("variable_declarator" | "parameter", "name")
            if place.node.next_named_sibling().is_none()
                && place.parent.parent().is_some_and(|list| list.has_error()) =>
        {
            OTHER
        }
        ("parameter" | "lambda_parameter" | "dim_statement" | "variable_declarator", "name")
        | (_, "variable") => DECLARED,
        _ => OTHER,
    }
}

fn objc(place: &Place) -> Use {
    if place.kind != "identifier" {
        return OTHER;
    }
    match (place.parent_kind, place.field) {
        (_, "declarator") | ("method_parameter", _) => DECLARED,
        // `for (Row *row in rows)`
        ("for_statement", "")
            if place
                .node
                .next_sibling()
                .is_some_and(|next| next.kind() == "in") =>
        {
            DECLARED
        }
        (_, "method" | "function" | "name" | "label")
        | ("property_attribute" | "struct_declarator" | "selector_expression", _)
        | ("method_definition" | "method_declaration" | "class_interface", _)
        | ("class_implementation" | "class_declaration" | "protocol_declaration", _)
        | ("protocol_reference_list" | "parameterized_arguments" | "attribute", _)
        | ("availability_attribute_specifier" | "macro_type_specifier" | "ERROR", _) => OTHER,
        _ => READ,
    }
}

fn lisp(place: &Place) -> Use {
    match (place.kind, place.parent_kind) {
        ("sym_lit", "quoting_lit" | "var_quoting_lit" | "defun_header") => OTHER,
        ("sym_lit", "package_lit") if place.field == "symbol" => {
            member(place, "package", "sym_lit")
        }
        ("sym_lit", "package_lit") => OTHER,
        ("sym_lit", _) => READ,
        _ => OTHER,
    }
}

/// Names no declarations: the scopes of `lang::lua` judge every read afterwards.
fn lua(place: &Place) -> Use {
    // `self` is the receiver of a method, which no parameter list names.
    if place.kind != "identifier" || place.text == "self" {
        return OTHER;
    }
    match (place.parent_kind, place.field) {
        ("variable_list", _) => {
            let around = |level: usize| {
                let index = place.ancestors.len().checked_sub(level);
                index.map(|index| place.ancestors[index].kind())
            };
            match (around(2), around(3)) {
                (Some("variable_declaration" | "for_generic_clause"), _)
                | (Some("assignment_statement"), Some("variable_declaration")) => OTHER,
                _ => READ,
            }
        }
        ("parameters", _) | ("for_numeric_clause", "name") => OTHER,
        // `{ limit = 1 }` names a field, `{ [limit] = 1 }` reads its name.
        ("field", "name")
            if place
                .node
                .prev_sibling()
                .is_none_or(|open| open.kind() != "[") =>
        {
            OTHER
        }
        ("dot_index_expression", "field") | ("method_index_expression", "method") => OTHER,
        // `function Row:open()` adds to the table, `Row.open()` is an edge to the function.
        ("dot_index_expression" | "method_index_expression", _)
            if place
                .ancestors
                .iter()
                .rev()
                .find(|around| {
                    !matches!(
                        around.kind(),
                        "dot_index_expression" | "method_index_expression"
                    )
                })
                .is_some_and(|around| {
                    matches!(around.kind(), "function_declaration" | "function_call")
                }) =>
        {
            OTHER
        }
        ("function_declaration" | "function_call", "name") => OTHER,
        ("goto_statement" | "label_statement" | "attribute" | "ERROR", _) => OTHER,
        _ => READ,
    }
}

fn zig(place: &Place) -> Use {
    if place.kind != "identifier" {
        return OTHER;
    }
    match (place.parent_kind, place.field) {
        // `limit += 1;` is a `variable_declaration` as well.
        ("variable_declaration", _)
            if place
                .node
                .prev_sibling()
                .is_some_and(|word| matches!(word.kind(), "const" | "var")) =>
        {
            DECLARED
        }
        ("parameter", "name") | ("payload", _) => DECLARED,
        ("field_expression", "member") => member(place, "object", "identifier"),
        ("container_field" | "function_declaration", "name") | ("call_expression", "function") => {
            OTHER
        }
        ("error_set_declaration" | "error_type" | "test_declaration", _)
        | ("block_label" | "break_label" | "ERROR", _) => OTHER,
        _ => READ,
    }
}

fn r(place: &Place) -> Use {
    if place.kind != "identifier" {
        return OTHER;
    }
    match (place.parent_kind, place.field) {
        ("binary_operator", field) => {
            let operator = place.parent.child_by_field_name("operator");
            match (field, operator.map_or("", |operator| operator.kind())) {
                ("lhs", "<-" | "=") | ("rhs", "->") if place.inside("function_definition") => {
                    DECLARED
                }
                // Another assignment outside functions keeps the variable of the file.
                ("lhs", "<-" | "=") | ("rhs", "->") => OTHER,
                _ => READ,
            }
        }
        ("parameter", "name") | ("for_statement", "variable") => DECLARED,
        ("argument", "name") | ("call", "function") => OTHER,
        ("extract_operator" | "namespace_operator", "rhs") | ("ERROR", _) => OTHER,
        _ => READ,
    }
}

fn fortran(place: &Place) -> Use {
    if place.kind != "identifier" {
        return OTHER;
    }
    let leads = place.node.prev_named_sibling().is_none();
    // `real(rk)` and `character(kind=ck)` spell a type, `character(limit)` reads a length.
    let spells_type = || {
        let named = place.parent.child_by_field_name("name");
        let is_character = |node: &Node| {
            let word = node.child(0).map(|word| word.kind());
            word.is_some_and(|word| word.eq_ignore_ascii_case("character"))
        };
        match named {
            Some(name) => name.byte_range().len() == "kind".len(),
            None => !place
                .ancestors
                .iter()
                .rev()
                .nth(1)
                .is_some_and(is_character),
        }
    };
    match (place.parent_kind, place.field) {
        ("kind" | "keyword_argument", _) if place.inside("kind") && spells_type() => OTHER,
        (_, "declarator") | ("init_declarator", "left") => DECLARED,
        ("sized_declarator", _) if leads => DECLARED,
        ("parameters" | "function_result", _) => DECLARED,
        ("call_expression", _) if leads => OTHER,
        ("keyword_argument", "name") | ("subroutine_call", "subroutine") => OTHER,
        ("included_items" | "use_alias" | "private_statement" | "public_statement", _)
        | ("base_type_specifier" | "ERROR", _) => OTHER,
        _ => READ,
    }
}

fn powershell(place: &Place) -> Use {
    if !matches!(place.kind, "variable" | "braced_variable" | "command_name") {
        return OTHER;
    }
    if matches!(place.parent_kind, "script_parameter" | "foreach_statement") {
        return DECLARED;
    }
    // Every level of precedence is a node: an assigned variable stands alone below all of them.
    let assigned = place
        .ancestors
        .iter()
        .rev()
        .take_while(|node| node.end_byte() == place.node.end_byte())
        .any(|node| node.kind() == "left_assignment_expression");
    // `$script:limit = 1` in a function writes the variable of the file.
    if assigned && !place.text.contains(':') && place.inside("script_block") {
        DECLARED
    } else {
        READ
    }
}

/// The name of `$limit`, `${limit}`, `@limit` and `$script:limit`.
pub(super) fn powershell_variable(text: &str) -> Option<&str> {
    let name = text.rsplit_once(']').map_or(text, |(_, name)| name).trim();
    let name = name.strip_prefix(['$', '@'])?;
    let name = name
        .strip_prefix('{')
        .and_then(|name| name.strip_suffix('}'))
        .unwrap_or(name);
    let name = match name.split_once(':') {
        Some((scope, name))
            if scope.eq_ignore_ascii_case("script") || scope.eq_ignore_ascii_case("global") =>
        {
            name
        }
        Some(_) => return None,
        None => name,
    };
    let is_name = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    is_name.then_some(name)
}
