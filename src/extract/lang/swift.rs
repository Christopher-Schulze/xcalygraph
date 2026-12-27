//! Swift: `public` and `open` exported, `XCTestCase` subclasses with their `test*` methods and
//! `@Test` functions as tests, `@main` types as entrypoints.

use super::Pack;
use crate::domain::facts::{FLAG_ENTRY, FLAG_TEST, SymKind};
use crate::domain::filetype::FileType;
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion};

#[cfg(grammar_patched_swift)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::swift()
}

#[cfg(not(grammar_patched_swift))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_swift::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Swift,
    language,
    query: include_str!("../queries/swift.scm"),
    hooks: Hooks {
        exported,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin,
    },
};

/// The source with `/` and `*` in string literals blanked at the same length: the scanner of the
/// grammar may take `"/*"` for the start of a comment and lose everything behind it.
pub(in crate::extract) fn without_comment_marks(source: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    use crate::extract::fast::lexer::{Lexer, Tok};
    let marked = |bytes: &[u8]| {
        bytes
            .windows(2)
            .any(|pair| matches!(pair, b"/*" | b"*/" | b"//"))
    };
    let mut plain = std::borrow::Cow::Borrowed(source);
    for token in Lexer::new_sw(source) {
        let range = token.start as usize..token.end as usize;
        if matches!(token.kind, Tok::Str | Tok::RawStr) && marked(&source[range.clone()]) {
            for byte in &mut plain.to_mut()[range] {
                if matches!(*byte, b'/' | b'*') {
                    *byte = b'.';
                }
            }
        }
    }
    plain
}

/// `rows` of `!rows` and `try rows`: what stands in front works on the whole call.
pub(in crate::extract) fn receiver(text: &str) -> &str {
    let mut text = text;
    loop {
        let rest = text.trim_start_matches(['!', '-', '+', '~']).trim_start();
        let rest = ["try? ", "try! ", "try ", "await "]
            .iter()
            .find_map(|word| rest.strip_prefix(word))
            .unwrap_or(rest)
            .trim_start();
        if rest.len() == text.len() {
            return text;
        }
        text = rest;
    }
}

fn exported(definition: &Definition) -> bool {
    let head = super::java::header(definition);
    head.split_whitespace()
        .any(|word| matches!(word, "public" | "open"))
}

fn flags(definition: &Definition, context: &FileContext) -> u8 {
    let head = super::java::header(definition);
    let first_line = definition.text.split('{').next().unwrap_or_default();
    let mut flags = 0;
    if definition.kind == SymKind::Class && first_line.contains("XCTestCase") {
        flags |= FLAG_TEST;
    }
    let test_file = crate::domain::role::is_test_path(FileType::Swift, context.path);
    let function = matches!(definition.kind, SymKind::Fn | SymKind::Method);
    if function
        && (head.contains("@Test")
            || (definition.name.starts_with("test")
                && (definition.inherited & FLAG_TEST != 0 || test_file)))
    {
        flags |= FLAG_TEST;
    }
    if head.contains("@main") {
        flags |= FLAG_ENTRY;
    }
    flags
}

/// Swift standard library names visible everywhere.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "print"
            | "debugPrint"
            | "fatalError"
            | "precondition"
            | "preconditionFailure"
            | "assert"
            | "assertionFailure"
            | "min"
            | "max"
            | "zip"
            | "stride"
            // `defer { .. }` is a call for the grammar.
            | "defer"
            | "String"
            | "Int"
            | "Double"
            | "Float"
            | "Bool"
            | "Character"
            | "Array"
            | "Dictionary"
            | "Set"
            | "Optional"
            | "Result"
            | "Error"
            | "Void"
            | "Any"
            | "AnyObject"
            | "Self"
    )
}
