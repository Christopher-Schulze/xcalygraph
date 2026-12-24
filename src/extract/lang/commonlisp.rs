//! Common Lisp: `in-package` names the module; `defgeneric` declares what `defmethod`s define;
//! special operators and standard functions are builtins.

use super::Pack;
use crate::domain::facts::FLAG_DECLARATION;
use crate::domain::filetype::FileType;
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion};

#[cfg(grammar_patched_commonlisp)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::commonlisp()
}

#[cfg(not(grammar_patched_commonlisp))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_commonlisp::LANGUAGE_COMMONLISP.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Lisp,
    language,
    query: include_str!("../queries/commonlisp.scm"),
    hooks: Hooks {
        exported: |_| true,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin,
    },
};

/// Stands for `loop`, whose clauses the grammar knows in part only: one it does not know, as
/// `for k of-type fixnum`, costs the definitions of the whole file. The word keeps its length.
pub const LOOP: &str = "l00p";

/// The source with every operator `loop` renamed; nothing if there is none.
pub fn mask(source: &[u8]) -> Option<Vec<u8>> {
    let mut masked = None;
    let mut at = 0;
    while let Some(&byte) = source.get(at) {
        let rest = &source[at..];
        at += match byte {
            b';' => memchr::memchr(b'\n', rest).unwrap_or(rest.len()),
            b'"' => {
                let mut end = 1;
                while rest.get(end).is_some_and(|byte| *byte != b'"') {
                    end += if rest[end] == b'\\' { 2 } else { 1 };
                }
                end + 1
            }
            b'#' if rest.starts_with(b"#|") => {
                memchr::memmem::find(rest, b"|#").map_or(rest.len(), |end| end + 2)
            }
            b'#' if rest.starts_with(b"#\\") => 3,
            b'(' if rest.len() > 5
                && rest[1..5].eq_ignore_ascii_case(b"loop")
                && !(rest[5].is_ascii_alphanumeric() || matches!(rest[5], b'-' | b'*' | b':')) =>
            {
                masked.get_or_insert_with(|| source.to_vec())[at + 1..at + 5]
                    .copy_from_slice(LOOP.as_bytes());
                5
            }
            _ => 1,
        };
    }
    masked
}

fn flags(definition: &Definition, _context: &FileContext) -> u8 {
    let generic = definition
        .text
        .trim_start_matches('(')
        .get(..10)
        .is_some_and(|head| head.eq_ignore_ascii_case("defgeneric"));
    if generic { FLAG_DECLARATION } else { 0 }
}

/// Operators that define something.
const DEFINING: [&str; 18] = [
    "defun",
    "defmacro",
    "defgeneric",
    "defmethod",
    "defclass",
    "define-condition",
    "defstruct",
    "defvar",
    "defparameter",
    "defconstant",
    "deftype",
    "defpackage",
    "define-package",
    "defsystem",
    "defsetf",
    "define-compiler-macro",
    "define-modify-macro",
    "define-symbol-macro",
];

const WITH: [&str; 14] = [
    "with-open-file",
    "with-open-stream",
    "with-slots",
    "with-accessors",
    "with-output-to-string",
    "with-input-from-string",
    "with-standard-io-syntax",
    "with-hash-table-iterator",
    "with-package-iterator",
    "with-simple-restart",
    "with-condition-restarts",
    "with-compilation-unit",
    "with-method-combination",
    "define-method-combination",
];

pub fn builtin(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    DEFINING.contains(&lower.as_str())
        || WITH.contains(&lower.as_str())
        || matches!(
            lower.as_str(),
            "let"
                | "let*"
                | "if"
                | "when"
                | "unless"
                | "cond"
                | "case"
                | "ecase"
                | "typecase"
                | "progn"
                | "prog1"
                | "setf"
                | "setq"
                | "lambda"
                | "loop"
                | "dolist"
                | "dotimes"
                | "do"
                | "format"
                | "list"
                | "cons"
                | "car"
                | "cdr"
                | "first"
                | "second"
                | "rest"
                | "last"
                | "append"
                | "mapcar"
                | "mapc"
                | "funcall"
                | "apply"
                | "eq"
                | "eql"
                | "equal"
                | "not"
                | "and"
                | "or"
                | "+"
                | "-"
                | "*"
                | "/"
                | "="
                | "<"
                | ">"
                | "<="
                | ">="
                | "declare"
                | "return"
                | "return-from"
                | "push"
                | "pop"
                | "nth"
                | "length"
                | "gethash"
                | "make-hash-table"
                | "slot-value"
                | "make-instance"
                | "error"
                | "values"
                | "multiple-value-bind"
                | "destructuring-bind"
                | "handler-case"
                | "unwind-protect"
                | "flet"
                | "labels"
                | "incf"
                | "decf"
                | "quote"
                | "function"
                | "assert"
                | "typep"
                | "null"
                | "member"
                | "assoc"
                | "find"
                | "remove"
                | "concatenate"
                | "string"
                | "intern"
                | "in-package"
                | "export"
                | "ignore-errors"
                | "block"
                | "tagbody"
                | "go"
                | "the"
                | "check-type"
                | "print"
                | "princ"
                | "terpri"
                | "vector"
                | "aref"
                | "elt"
                | "subseq"
                | "reverse"
                | "sort"
                | "reduce"
                | "zerop"
                | "1+"
                | "1-"
                | "car*"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loops_are_renamed_in_code_only() {
        for (source, expected) in [
            ("(loop for x in y)", "(l00p for x in y)"),
            ("(LOOP)", "(l00p)"),
            ("(loop-rows x) (loops)", "(loop-rows x) (loops)"),
            (
                "; (loop)\n\"(loop)\" #\\( #|(loop)|# (loop)",
                "; (loop)\n\"(loop)\" #\\( #|(loop)|# (l00p)",
            ),
            ("\"(loop", "\"(loop"),
        ] {
            let masked = mask(source.as_bytes()).unwrap_or_else(|| source.as_bytes().to_vec());
            assert_eq!(String::from_utf8_lossy(&masked), expected);
        }
    }
}
