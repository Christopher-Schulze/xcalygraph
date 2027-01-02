//! Scala: public unless `private`, JUnit and ScalaTest suites (`*Spec`, `*Suite`), `main` and
//! `@main` entrypoints; imports and annotations as in Java.

use super::Pack;
use super::header;
use super::java::{jvm_flags, jvm_import};
use crate::domain::filetype::FileType;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion};

#[cfg(grammar_patched_scala)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::scala()
}

#[cfg(not(grammar_patched_scala))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_scala::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Scala,
    language,
    query: include_str!("../queries/scala.scm"),
    hooks: Hooks {
        exported,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(jvm_import),
        builtin,
    },
};

fn exported(definition: &Definition) -> bool {
    !header(definition)
        .split_whitespace()
        .any(|word| word == "private" || word.starts_with("private["))
}

fn flags(definition: &Definition, context: &FileContext) -> u8 {
    jvm_flags(
        definition,
        context,
        FileType::Scala,
        &["Spec", "Suite"],
        false,
    )
}

/// Scala standard library types and functions visible without import, and the signs that stand
/// for a type without a name: `List[?]`, `Either[String, *]`, `F[+_]`.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "Int"
            | "Long"
            | "Short"
            | "Byte"
            | "Double"
            | "Float"
            | "Boolean"
            | "Char"
            | "Unit"
            | "Any"
            | "AnyRef"
            | "AnyVal"
            | "Nothing"
            | "Null"
            | "Option"
            | "Some"
            | "None"
            | "Either"
            | "Left"
            | "Right"
            | "List"
            | "Nil"
            | "Seq"
            | "Vector"
            | "Map"
            | "Set"
            | "Array"
            | "Iterator"
            | "Future"
            | "Try"
            | "Success"
            | "Failure"
            | "Throwable"
            | "Exception"
            | "RuntimeException"
            | "IllegalArgumentException"
            | "IllegalStateException"
            | "println"
            | "print"
            | "assert"
            | "override"
            | "deprecated"
            | "?"
            | "*"
            | "+_"
            | "-_"
    )
}
