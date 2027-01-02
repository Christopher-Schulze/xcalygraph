//! Language packs: grammar, query and hooks per deep language (`docs/decisions.md` D16).

#[cfg(feature = "lang-bash")]
pub mod bash;
#[cfg(feature = "lang-bash")]
mod bash_idioms;
#[cfg(any(feature = "lang-elixir", feature = "lang-erlang"))]
pub mod beam;
#[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
pub mod c;
#[cfg(feature = "lang-commonlisp")]
pub mod commonlisp;
#[cfg(feature = "lang-cpp")]
pub mod cpp;
#[cfg(any(feature = "lang-csharp", feature = "lang-vbnet"))]
pub mod csharp;
#[cfg(feature = "lang-dart")]
pub mod dart;
#[cfg(feature = "lang-fortran")]
pub mod fortran;
#[cfg(feature = "lang-go")]
pub mod go;
#[cfg(feature = "lang-groovy")]
pub mod groovy;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-scala",
    feature = "lang-groovy"
))]
pub mod java;
#[cfg(feature = "lang-julia")]
pub mod julia;
#[cfg(feature = "lang-kotlin")]
pub mod kotlin;
#[cfg(feature = "lang-lua")]
pub mod lua;
#[cfg(feature = "lang-objc")]
pub mod objc;
#[cfg(feature = "lang-ocaml")]
pub mod ocaml;
#[cfg(feature = "lang-pascal")]
pub mod pascal;
#[cfg(feature = "lang-php")]
pub mod php;
#[cfg(feature = "lang-python")]
pub mod python;
#[cfg(feature = "lang-r")]
pub mod r;
#[cfg(feature = "lang-ruby")]
pub mod ruby;
#[cfg(feature = "lang-rust")]
pub mod rust;
#[cfg(feature = "lang-scala")]
pub mod scala;
#[cfg(feature = "lang-solidity")]
pub mod solidity;
#[cfg(feature = "lang-swift")]
pub mod swift;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub mod typescript;
#[cfg(feature = "lang-vbnet")]
pub mod vbnet;
#[cfg(feature = "lang-zig")]
pub mod zig;

use std::sync::OnceLock;

use tree_sitter::{Language, Query};

use super::engine::Hooks;
use crate::domain::filetype::FileType;

/// Text of a definition before its name as a whole word: modifiers, annotations, return type.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-scala",
    feature = "lang-groovy",
    feature = "lang-csharp",
    feature = "lang-vbnet",
    feature = "lang-swift",
    feature = "lang-php"
))]
fn header<'a>(definition: &super::engine::Definition<'a>) -> &'a str {
    let text = definition.text;
    let word =
        |ch: Option<char>| ch.is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '@');
    crate::domain::places::places(text, definition.name)
        .find(|(start, name)| {
            !word(text[..*start].chars().next_back())
                && !word(text[start + name.len()..].chars().next())
        })
        .map_or(text, |(start, _)| &text[..start])
}

pub struct Pack {
    pub file_type: FileType,
    /// Path suffixes this pack is restricted to (dialects such as `.tsx`); empty for all.
    pub suffixes: &'static [&'static str],
    /// Grammar for a file path (some languages switch dialects by suffix).
    pub language: fn(&str) -> Language,
    pub query: &'static str,
    pub hooks: Hooks,
}

const PACKS: &[&Pack] = &[
    #[cfg(feature = "lang-go")]
    &go::PACK,
    #[cfg(feature = "lang-rust")]
    &rust::PACK,
    #[cfg(feature = "lang-python")]
    &python::PACK,
    #[cfg(feature = "lang-typescript")]
    &typescript::TSX,
    #[cfg(feature = "lang-typescript")]
    &typescript::TYPESCRIPT,
    #[cfg(feature = "lang-javascript")]
    &typescript::JAVASCRIPT,
    #[cfg(feature = "lang-bash")]
    &bash::PACK,
    #[cfg(feature = "lang-java")]
    &java::PACK,
    #[cfg(feature = "lang-kotlin")]
    &kotlin::PACK,
    #[cfg(feature = "lang-scala")]
    &scala::PACK,
    #[cfg(feature = "lang-groovy")]
    &groovy::PACK,
    #[cfg(feature = "lang-csharp")]
    &csharp::PACK,
    #[cfg(feature = "lang-c")]
    &c::PACK,
    #[cfg(feature = "lang-cpp")]
    &cpp::PACK,
    #[cfg(feature = "lang-objc")]
    &objc::PACK,
    #[cfg(feature = "lang-swift")]
    &swift::PACK,
    #[cfg(feature = "lang-ruby")]
    &ruby::PACK,
    #[cfg(feature = "lang-php")]
    &php::PACK,
    #[cfg(feature = "lang-dart")]
    &dart::PACK,
    #[cfg(feature = "lang-elixir")]
    &beam::ELIXIR,
    #[cfg(feature = "lang-erlang")]
    &beam::ERLANG,
    #[cfg(feature = "lang-lua")]
    &lua::PACK,
    #[cfg(feature = "lang-zig")]
    &zig::PACK,
    #[cfg(feature = "lang-julia")]
    &julia::PACK,
    #[cfg(feature = "lang-r")]
    &r::PACK,
    #[cfg(feature = "lang-ocaml")]
    &ocaml::INTERFACE,
    #[cfg(feature = "lang-ocaml")]
    &ocaml::IMPLEMENTATION,
    #[cfg(feature = "lang-fortran")]
    &fortran::PACK,
    #[cfg(feature = "lang-pascal")]
    &pascal::PACK,
    #[cfg(feature = "lang-commonlisp")]
    &commonlisp::PACK,
    #[cfg(feature = "lang-solidity")]
    &solidity::PACK,
];

/// One lazily compiled query per pack: a refresh compiles only the languages it extracts.
static QUERIES: [OnceLock<Option<Query>>; PACKS.len()] = [const { OnceLock::new() }; PACKS.len()];
static QUERIES_WITHOUT_TEST_CALLBACKS: [OnceLock<Option<Query>>; PACKS.len()] =
    [const { OnceLock::new() }; PACKS.len()];

/// Whether extraction of this file type records local bindings (`@binding.name`), so a local
/// variable can shadow a same-named function. Without them a bare name is not evidence of the
/// function it names. File types without a pack of their own (HTML, Vue, Svelte, Astro) are
/// extracted through their embedded script packs, which record bindings.
pub fn records_local_bindings(file_type: FileType) -> bool {
    static WITHOUT: OnceLock<Vec<FileType>> = OnceLock::new();
    // Lua annotates references in its scope pass on the parsed tree, Go drops hidden names.
    if matches!(file_type, FileType::Lua | FileType::Go) {
        return true;
    }
    !WITHOUT
        .get_or_init(|| {
            PACKS
                .iter()
                .map(|pack| pack.file_type)
                .filter(|&file_type| {
                    !PACKS.iter().any(|pack| {
                        pack.file_type == file_type && pack.query.contains("@binding.name")
                    })
                })
                .collect()
        })
        .contains(&file_type)
}

/// Pack and compiled query for a file type; `None` when the grammar is not compiled in or its
/// query fails to compile (covered by tests).
pub fn lookup(
    file_type: FileType,
    path: &str,
) -> Option<(&'static Pack, Language, &'static Query)> {
    lookup_for_source(file_type, path, None)
}

pub(super) fn lookup_for_source(
    file_type: FileType,
    path: &str,
    source: Option<&[u8]>,
) -> Option<(&'static Pack, Language, &'static Query)> {
    let index = PACKS.iter().position(|pack| {
        pack.file_type == file_type
            && (pack.suffixes.is_empty()
                || pack.suffixes.iter().any(|suffix| path.ends_with(suffix)))
    })?;
    let pack = PACKS[index];
    // Named callbacks only survive extraction when a test-role file has an environment fact.
    // The process.env query requires the literal receiver, so missing bytes rule out that fact.
    let skip_callbacks = matches!(file_type, FileType::JavaScript | FileType::TypeScript)
        && source.is_some_and(|source| {
            !super::engine::js_test_role(path) || memchr::memmem::find(source, b"process").is_none()
        });
    let queries = if skip_callbacks {
        &QUERIES_WITHOUT_TEST_CALLBACKS
    } else {
        &QUERIES
    };
    let query = queries[index]
        .get_or_init(|| {
            let mut query = Query::new(&(pack.language)(""), pack.query).ok()?;
            if skip_callbacks {
                for pattern in 0..query.pattern_count() {
                    let start = query.start_byte_for_pattern(pattern);
                    let end = query.end_byte_for_pattern(pattern);
                    if pack.query[start..end].contains("@test.declaration") {
                        query.disable_pattern(pattern);
                    }
                }
            }
            Some(query)
        })
        .as_ref()?;
    Some((pack, (pack.language)(path), query))
}

pub fn all_packs() -> &'static [&'static Pack] {
    PACKS
}

#[cfg(test)]
pub fn packs() -> &'static [&'static Pack] {
    PACKS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_query_compiles() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        // Production queries skip the parse-table analysis. Check every pattern
        // without starting a second pool alongside the other tests.
        for pack in packs() {
            let compiled = Query::new_analyzed(&(pack.language)(""), pack.query);
            assert!(
                compiled.is_ok(),
                "{}: {:?}",
                pack.file_type.id(),
                compiled.err()
            );
        }
        proof.keep();
    }

    #[cfg(feature = "lang-python")]
    fn python() -> Result<Language, &'static str> {
        packs()
            .iter()
            .find(|pack| pack.file_type == FileType::Python)
            .map(|pack| (pack.language)(""))
            .ok_or("python pack")
    }

    #[cfg(feature = "lang-python")]
    fn match_count(language: &Language, source: &[u8], query: &Query) -> Option<usize> {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(language).ok()?;
        let tree = parser.parse(source, None)?;
        let mut cursor = tree_sitter::QueryCursor::new();
        let mut found = cursor.matches(query, tree.root_node(), source);
        let mut count = 0;
        while tree_sitter::StreamingIterator::next(&mut found).is_some() {
            count += 1;
        }
        Some(count)
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn queries_without_analysis_keep_every_match() -> Result<(), Box<dyn std::error::Error>> {
        let language = python()?;
        let decorated = "(decorated_definition (decorator (call)) \
            definition: (function_definition name: (identifier) @name))";
        for (source, pattern) in [
            (
                &b"@plain\n@with_call()\ndef f():\n    pass\n"[..],
                decorated,
            ),
            (
                &b"@with_call()\n@plain\ndef f():\n    pass\n"[..],
                decorated,
            ),
            (
                &b"def f():\n    a\n    b\n    pass\n"[..],
                "(block (expression_statement) . (pass_statement) @p)",
            ),
        ] {
            let plain = Query::new(&language, pattern)?;
            let analyzed = Query::new_analyzed(&language, pattern)?;
            assert_eq!(match_count(&language, source, &plain), Some(1), "{pattern}");
            assert_eq!(
                match_count(&language, source, &analyzed),
                Some(1),
                "{pattern}"
            );
        }
        Ok(())
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn saturated_query_marks_extraction_incomplete() -> Result<(), Box<dyn std::error::Error>> {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return Ok(());
        }
        let language = python()?;
        let pattern = "(block (expression_statement (identifier) @name) (pass_statement))";
        let plain = Query::new(&language, pattern)?;
        let analyzed = Query::new_analyzed(&language, pattern)?;
        let source = |count| format!("def example():\n{}    pass\n", "    value\n".repeat(count));
        let small = source(64);
        assert_eq!(match_count(&language, small.as_bytes(), &plain), Some(64));
        assert_eq!(
            match_count(&language, small.as_bytes(), &analyzed),
            Some(64)
        );
        let saturated = source(4100);
        for query in [&plain, &analyzed] {
            let parsed = super::super::engine::extract(
                &language,
                query,
                &python::PACK.hooks,
                "example.py",
                saturated.as_bytes(),
                true,
            );
            assert_eq!(
                parsed.facts.coverage,
                crate::domain::facts::Coverage::MatchLimit
            );
            assert!(parsed.incomplete);
        }
        proof.keep();
        Ok(())
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn only_the_analysis_rejects_impossible_patterns() -> Result<(), Box<dyn std::error::Error>> {
        let language = python()?;
        let impossible = "(function_definition (pass_statement) @x)";
        assert!(Query::new(&language, impossible).is_ok());
        assert!(Query::new_analyzed(&language, impossible).is_err());
        Ok(())
    }
}
