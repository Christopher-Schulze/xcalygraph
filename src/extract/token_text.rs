//! The tokens of a file with their text: brackets, type arguments and names, shared by the
//! passes that type the names of a language.

use super::constant_reads::Scopes;
use super::fast::lexer::{Tok, Token};
use crate::domain::facts::Binding;

pub(super) struct TokenText<'t> {
    pub(super) text: &'t str,
    pub(super) tokens: std::rc::Rc<Vec<Token>>,
    /// The text of each token: the passes ask for it dozens of times.
    words: Vec<&'t str>,
}

impl<'t> TokenText<'t> {
    pub(super) fn new(text: &'t str, tokens: impl Into<std::rc::Rc<Vec<Token>>>) -> Self {
        let tokens = tokens.into();
        let words = tokens
            .iter()
            .map(|token| &text[token.start as usize..token.end as usize])
            .collect();
        Self {
            text,
            tokens,
            words,
        }
    }

    pub(super) fn at(&self, index: usize) -> &'t str {
        self.words.get(index).copied().unwrap_or("")
    }

    pub(super) fn is_word(&self, index: usize) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| token.kind == Tok::Word)
    }

    /// Whether the next token follows without a space.
    pub(super) fn joined(&self, index: usize) -> bool {
        matches!(
            (self.tokens.get(index), self.tokens.get(index + 1)),
            (Some(one), Some(next)) if one.end == next.start
        )
    }

    pub(super) fn binding(
        &self,
        scopes: &Scopes<'_>,
        name: usize,
        type_name: String,
        declared: bool,
        visibility: Option<std::ops::Range<u32>>,
    ) -> Binding {
        let token = &self.tokens[name];
        Binding {
            scope: scopes.at(token.start as usize),
            name: self.at(name).into(),
            type_name: type_name.into(),
            line: token.line,
            visibility,
            value_byte: token.start,
            declared,
        }
    }

    /// Index behind the bracket group that starts at `open`.
    pub(super) fn behind(&self, open: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for index in open..self.tokens.len() {
            match self.at(index) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Index behind the type arguments that start at `open`; nothing for a comparison.
    #[cfg(any(feature = "lang-csharp", feature = "lang-dart", feature = "lang-swift"))]
    pub(super) fn behind_types(&self, open: usize) -> Option<usize> {
        let (mut depth, mut inside) = (0_usize, 0_usize);
        for index in open..self.tokens.len().min(open + 64) {
            match self.at(index) {
                "<" => depth += 1,
                // `Queue<(at: Int) -> Void>`
                "-" if self.at(index + 1) == ">" => {}
                ">" if self.at(index - 1) == "-" => {}
                ":" if inside > 0 => {}
                "(" | "[" => inside += 1,
                ")" | "]" => inside = inside.checked_sub(1)?,
                ">" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                "," | "." | "?" => {}
                _ if self.is_word(index) => {}
                _ => return None,
            }
        }
        None
    }

    /// The only type argument of the group `open..end`.
    #[cfg(any(feature = "lang-csharp", feature = "lang-dart", feature = "lang-swift"))]
    pub(super) fn single(&self, open: usize, end: usize) -> Option<&'t str> {
        let mut depth = 0_i32;
        for index in open + 1..end - 1 {
            match self.at(index) {
                "<" | "(" | "[" => depth += 1,
                ">" | ")" | "]" => depth -= 1,
                "," if depth == 0 => return None,
                _ => {}
            }
        }
        let (first, last) = (self.tokens.get(open)?, self.tokens.get(end - 1)?);
        Some(self.text[first.end as usize..last.start as usize].trim())
    }

    /// Index of the bracket that `close` closes.
    #[cfg(any(feature = "lang-csharp", feature = "lang-dart"))]
    pub(super) fn before(&self, close: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for index in (0..=close).rev() {
            match self.at(index) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index);
                    }
                }
                _ => {}
            }
        }
        None
    }
}
