//! OCaml: implementations (`.ml`) and interfaces (`.mli`, specifications as declarations).

use super::Pack;
use crate::domain::facts::FLAG_DECLARATION;
use crate::domain::filetype::FileType;
use crate::extract::engine::{self, Hooks, ImportExpansion};

pub fn builtin(name: &str) -> bool {
    matches!(
        name,
        "print_endline"
            | "print_string"
            | "print_int"
            | "print_newline"
            | "failwith"
            | "raise"
            | "ignore"
            | "fst"
            | "snd"
            | "not"
            | "ref"
            | "invalid_arg"
            | "string_of_int"
            | "int_of_string"
            | "compare"
            | "min"
            | "max"
            | "incr"
            | "decr"
    )
}

#[cfg(grammar_patched_ocaml)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::ocaml()
}

#[cfg(not(grammar_patched_ocaml))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_ocaml::LANGUAGE_OCAML.into()
}

/// The definition that a name belongs to: `let f x = .. and g y = ..` is one node, `g` starts at
/// its own binding.
pub fn binding_of<'t>(
    definition: tree_sitter::Node<'t>,
    name: tree_sitter::Node<'t>,
) -> tree_sitter::Node<'t> {
    let mut cursor = definition.walk();
    let first = definition
        .named_children(&mut cursor)
        .find(|child| child.kind() == "let_binding");
    let mut node = name;
    while node.kind() != "let_binding" {
        match node.parent() {
            Some(parent) if parent != definition => node = parent,
            _ => return definition,
        }
    }
    if first == Some(node) {
        definition
    } else {
        node
    }
}

/// `and` in front of a binding that is not the first of its definition.
fn prefix(kind: crate::domain::facts::SymKind, text: &str) -> &'static str {
    use crate::domain::facts::SymKind;
    let first = text
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    if matches!(kind, SymKind::Fn | SymKind::Const) && !matches!(first, "let" | "external" | "val")
    {
        "and "
    } else {
        ""
    }
}

pub static IMPLEMENTATION: Pack = Pack {
    suffixes: &[],
    file_type: FileType::OCaml,
    language,
    query: include_str!("../queries/ocaml.scm"),
    hooks: Hooks {
        exported: |_| true,
        signature_prefix: prefix,
        flags: |_, _| 0,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin,
    },
};

pub static INTERFACE: Pack = Pack {
    suffixes: &[".mli"],
    file_type: FileType::OCaml,
    language: |_| tree_sitter_ocaml::LANGUAGE_OCAML_INTERFACE.into(),
    query: include_str!("../queries/ocaml_interface.scm"),
    hooks: Hooks {
        exported: |_| true,
        signature_prefix: |_, _| "",
        flags: |_, _| FLAG_DECLARATION,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin,
    },
};
