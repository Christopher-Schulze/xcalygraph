//! Fortran: `program` units as entrypoints; module procedures visible through `use`.

use super::Pack;
use crate::domain::facts::{FLAG_DECLARATION, SymKind};
use crate::domain::filetype::FileType;
use crate::extract::engine::{self, Hooks, ImportExpansion};

#[cfg(grammar_patched_fortran)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::fortran()
}

#[cfg(not(grammar_patched_fortran))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_fortran::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Fortran,
    language,
    query: include_str!("../queries/fortran.scm"),
    hooks: Hooks {
        exported: |_| true,
        signature_prefix: |_, _| "",
        // `procedure :: load` declares the binding of a procedure that stands in the module.
        flags: |definition, _| {
            let bound = definition.kind == SymKind::Method && !definition.text.contains("=>");
            if bound { FLAG_DECLARATION } else { 0 }
        },
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin: |name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "size"
                    | "allocated"
                    | "present"
                    | "trim"
                    | "len"
                    | "len_trim"
                    | "abs"
                    | "sqrt"
                    | "max"
                    | "min"
                    | "mod"
                    | "real"
                    | "int"
                    | "dble"
                    | "sum"
                    | "maxval"
                    | "minval"
                    | "associated"
                    | "adjustl"
                    | "get_environment_variable"
                    | "get_command_argument"
                    | "exp"
                    | "log"
                    | "sin"
                    | "cos"
                    | "huge"
                    | "tiny"
                    | "epsilon"
                    | "kind"
                    | "allocate"
                    | "deallocate"
                    | "nint"
                    | "floor"
            )
        },
    },
};
