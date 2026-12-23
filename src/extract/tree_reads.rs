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
        _ => return None,
    };
    Some(hook)
}

/// A name in the tree with the part it plays in its parent.
struct Place<'t> {
    node: Node<'t>,
    kind: &'t str,
    parent: Node<'t>,
    parent_kind: &'t str,
    field: &'t str,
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
    let folds_case = is(FileType::Pascal) || is(FileType::VbNet) || is(FileType::Lisp);
    let role: fn(&Place) -> Use = if is(FileType::OCaml) {
        ocaml
    } else if is(FileType::Pascal) {
        pascal
    } else if is(FileType::VbNet) {
        vbnet
    } else if is(FileType::ObjC) {
        objc
    } else {
        lisp
    };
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
            if !spellings.is_empty()
                && let Some(spelling) = spellings.get(&word.to_ascii_lowercase())
            {
                word = spelling;
            }
            if reader.matters(word) {
                let place = Place {
                    node,
                    kind: node.kind(),
                    parent,
                    parent_kind: parent.kind(),
                    field: cursor.field_name().unwrap_or_default(),
                };
                let start = node.start_byte() as u32;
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
