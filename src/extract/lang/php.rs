//! PHP: public unless `private`/`protected`, PHPUnit `test*` methods and `#[Test]`, `use`
//! statements per imported name.

use super::Pack;
use crate::domain::facts::{self, FLAG_TEST, Import, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::name::Name;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion};

#[cfg(grammar_patched_php)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::php()
}

#[cfg(not(grammar_patched_php))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_php::LANGUAGE_PHP.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Php,
    language,
    query: include_str!("../queries/php.scm"),
    hooks: Hooks {
        exported,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(use_import),
        builtin,
    },
};

fn exported(definition: &Definition) -> bool {
    let head = super::java::header(definition);
    !head
        .split_whitespace()
        .any(|word| matches!(word, "private" | "protected"))
}

fn flags(definition: &Definition, context: &FileContext) -> u8 {
    let head = super::java::header(definition);
    let method = definition.kind == SymKind::Method;
    let test_file = crate::domain::role::is_test_path(FileType::Php, context.path);
    if method && ((definition.name.starts_with("test") && test_file) || head.contains("#[Test]")) {
        FLAG_TEST
    } else {
        0
    }
}

/// `use A\B\C;`, `use A\B\C as D;`, `use A\B\{C, D as E};`, `use function A\f;` -> spec `A\B`,
/// name `C`, alias.
fn use_import(statement: &str, line: u32, _reexport: bool) -> Vec<Import> {
    let text = facts::normalize_space(&without_comments(statement))
        .replace(" \\", "\\")
        .replace("\\ ", "\\");
    let text = text
        .get("use".len()..)
        .unwrap_or_default()
        .trim_end_matches(';');
    let (base, group) = match without_kind(text).split_once('{') {
        Some((base, group)) => (base.trim(), group.trim_end().trim_end_matches('}')),
        None => ("", text),
    };
    group
        .split(',')
        .filter_map(|part| {
            let part = without_kind(part);
            // The words are ASCII, so their places are the same in both cases.
            let (path, alias) = match part.to_ascii_lowercase().find(" as ") {
                Some(at) => (&part[..at], Some(part[at + " as ".len()..].trim())),
                None => (part, None),
            };
            let path = format!("{base}{}", path.trim());
            let path = path.trim_start_matches('\\');
            let (spec, name) = path.rsplit_once('\\').unwrap_or(("", path));
            (!name.is_empty()).then(|| Import {
                spec: spec.into(),
                alias: alias.map(Name::from),
                names: vec![name.into()],
                line,
                reexport: false,
                type_only: false,
            })
        })
        .collect()
}

/// `function A\f` and `const A\B` without their first word.
fn without_kind(part: &str) -> &str {
    let part = part.trim();
    ["function ", "const "]
        .iter()
        .find_map(|kind| {
            let head = part.get(..kind.len())?;
            head.eq_ignore_ascii_case(kind)
                .then(|| part[kind.len()..].trim_start())
        })
        .unwrap_or(part)
}

/// An import with a blank for each comment in it.
fn without_comments(statement: &str) -> String {
    let mut kept = String::with_capacity(statement.len());
    let mut rest = statement;
    while let Some(start) = rest.find(['/', '#']) {
        kept.push_str(&rest[..start]);
        kept.push(' ');
        let comment = &rest[start..];
        let end = match comment.strip_prefix("/*") {
            Some(body) => body.find("*/").map(|end| end + "/**/".len()),
            None => comment.find(['\n', '\r']),
        };
        rest = end.map_or("", |end| &comment[end..]);
    }
    kept.push_str(rest);
    kept
}

/// PHP built-in functions and classes: references to them carry no project edge.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "count"
            | "strlen"
            | "array_map"
            | "array_filter"
            | "array_keys"
            | "array_values"
            | "in_array"
            | "isset"
            | "empty"
            | "unset"
            | "sprintf"
            | "printf"
            | "echo"
            | "print"
            | "json_encode"
            | "json_decode"
            | "implode"
            | "explode"
            | "str_replace"
            | "trim"
            | "is_array"
            | "is_string"
            | "Exception"
            | "InvalidArgumentException"
            | "RuntimeException"
            | "stdClass"
            | "self"
            | "static"
            | "parent"
            | "string"
            | "int"
            | "bool"
            | "array"
            | "void"
            | "mixed"
            | "null"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_statements_expand_per_name() {
        let specs = |text: &str| -> Vec<(String, String, Option<String>)> {
            use_import(text, 1, false)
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
        };
        assert_eq!(
            specs("use App\\Store\\Repo;"),
            [("App\\Store".to_owned(), "Repo".to_owned(), None)]
        );
        assert_eq!(
            specs("use App\\Store\\{Repo, Row as R};"),
            [
                ("App\\Store".to_owned(), "Repo".to_owned(), None),
                (
                    "App\\Store".to_owned(),
                    "Row".to_owned(),
                    Some("R".to_owned())
                )
            ]
        );
        assert_eq!(
            specs("use function App\\helpers\\format;"),
            [("App\\helpers".to_owned(), "format".to_owned(), None)]
        );
        assert_eq!(
            specs("Use \\App\\{ // of rows\n  function load,\n  Const MAX AS Most, /* a, b */\n};"),
            [
                ("App".to_owned(), "load".to_owned(), None),
                ("App".to_owned(), "MAX".to_owned(), Some("Most".to_owned()))
            ]
        );
        assert_eq!(
            specs("use App\\Row\n  as Entry, Constant;"),
            [
                ("App".to_owned(), "Row".to_owned(), Some("Entry".to_owned())),
                (String::new(), "Constant".to_owned(), None)
            ]
        );
    }
}
