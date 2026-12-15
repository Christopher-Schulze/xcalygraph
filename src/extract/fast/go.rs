//! Go fast extractor (TASK 227): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/go.scm` plus engine assembly), or bails so
//! the engine runs unchanged. Bail is the only correct answer for anything the skim does not
//! understand with certainty: a syntax error, an unusual construct, an unterminated literal,
//! a partial match-limit risk, or SQL-bearing string literals when `capture_sql` asks the
//! engine's SQL post-parse to run (that pass needs the syntax tree).
//!
//! The skim lands with the Go gate; until then every file bails.

use crate::extract::engine::Parsed;

/// Extracts Go facts without a syntax tree, or returns `None` (bail) for the engine path.
/// `capture_sql` mirrors the dispatch: role Src/Test/Gen code files also scan string
/// literals for embedded SQL through a tree-walking post-parse.
pub fn extract(
    _path: &str,
    _source: &[u8],
    _capture_identities: bool,
    _capture_sql: bool,
) -> Option<Parsed> {
    None
}
