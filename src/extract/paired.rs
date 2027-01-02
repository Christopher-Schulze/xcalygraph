//! Tokens with the partner of every bracket, for the readers of templates and of the code that
//! renders them.

use std::borrow::Cow;
use std::cell::OnceCell;

use super::fast::lexer::{Tok, Token};

/// Tokens with the partner of every bracket, for readers that jump over groups.
pub(super) struct Paired<'t> {
    pub(super) text: &'t str,
    pub(super) tokens: Cow<'t, [Token]>,
    /// Index of the other bracket of a pair, the `${` of a template string included; the end for
    /// one that nothing closes, the own index for every other token.
    pub(super) partner: Cow<'t, [u32]>,
}

/// The tokens of one source, read at the first question about it and kept beside it.
#[derive(Default)]
pub struct Lexed(OnceCell<Option<(Vec<Token>, Vec<u32>)>>);

impl Lexed {
    /// `None` from `read`: no lexer for the language.
    pub(super) fn paired<'t>(
        &'t self,
        text: &'t str,
        read: impl FnOnce() -> Option<Paired<'t>>,
    ) -> Option<Paired<'t>> {
        let kept = self.0.get_or_init(|| {
            read().map(|paired| (paired.tokens.into_owned(), paired.partner.into_owned()))
        });
        let (tokens, partner) = kept.as_ref()?;
        Some(Paired {
            text,
            tokens: Cow::Borrowed(tokens),
            partner: Cow::Borrowed(partner),
        })
    }
}

impl<'t> Paired<'t> {
    /// Leaves comments out.
    pub(super) fn new(text: &'t str, tokens: impl Iterator<Item = Token>) -> Self {
        let tokens: Vec<Token> = tokens
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .collect();
        let mut partner: Vec<u32> = (0..tokens.len() as u32).collect();
        let bytes = text.as_bytes();
        let mut open: Vec<usize> = Vec::new();
        for (at, token) in tokens.iter().enumerate() {
            let sign = bytes[token.start as usize];
            let opens = match token.kind {
                Tok::Punct => matches!(sign, b'(' | b'[' | b'{'),
                Tok::RawStr => bytes[..token.end as usize].ends_with(b"${"),
                _ => false,
            };
            if opens {
                partner[at] = tokens.len() as u32;
                open.push(at);
            } else if token.kind == Tok::Punct
                && matches!(sign, b')' | b']' | b'}')
                && let Some(open) = open.pop()
            {
                partner[open] = at as u32;
                partner[at] = open as u32;
            }
        }
        Self {
            text,
            tokens: Cow::Owned(tokens),
            partner: Cow::Owned(partner),
        }
    }

    pub(super) fn count(&self) -> usize {
        self.tokens.len()
    }

    pub(super) fn at(&self, index: usize) -> &'t str {
        self.tokens.get(index).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    /// One-byte punctuation or a single letter, zero for longer or absent tokens.
    pub(super) fn byte(&self, index: usize) -> u8 {
        match self.tokens.get(index) {
            Some(token) if token.end == token.start + 1 => {
                self.text.as_bytes()[token.start as usize]
            }
            _ => 0,
        }
    }

    pub(super) fn is_word(&self, index: usize) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| token.kind == Tok::Word)
    }

    pub(super) fn before(&self, index: usize, steps: usize) -> &'t str {
        index.checked_sub(steps).map_or("", |index| self.at(index))
    }

    /// Where a token starts; the last one for what stands behind the end of a cut file.
    pub(super) fn start(&self, index: usize) -> usize {
        let token = self.tokens.get(index).or(self.tokens.last());
        token.map_or(0, |token| token.start as usize)
    }

    pub(super) fn line(&self, index: usize) -> u32 {
        let token = self.tokens.get(index).or(self.tokens.last());
        token.map_or(1, |token| token.line)
    }

    /// The first token on `line` or behind it.
    pub(super) fn first_from(&self, line: u32) -> usize {
        self.tokens.partition_point(|token| token.line < line)
    }

    pub(super) fn opens(&self, index: usize) -> bool {
        self.partner
            .get(index)
            .is_some_and(|&partner| partner as usize > index)
    }

    /// Behind the bracket that closes the one at `open`.
    pub(super) fn behind(&self, open: usize) -> usize {
        self.partner
            .get(open)
            .map_or(self.count(), |&close| close as usize + 1)
            .min(self.count())
    }

    /// The tokens of each argument of the group with its bracket at `open`.
    pub(super) fn arguments(&self, open: usize) -> Vec<std::ops::Range<usize>> {
        let close = self.partner.get(open).map_or(open, |&at| at as usize);
        self.parts(open + 1..close.min(self.count()))
    }

    /// The parts between the commas of a range.
    pub(super) fn parts(&self, range: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
        let mut parts = Vec::new();
        let (mut start, mut at) = (range.start, range.start);
        while at < range.end {
            if self.opens(at) {
                at = self.behind(at);
                continue;
            }
            if self.byte(at) == b',' {
                parts.push(start..at);
                start = at + 1;
            }
            at += 1;
        }
        if start < range.end {
            parts.push(start..range.end);
        }
        parts
    }

    /// The text between the quotes of a string token, with its quote.
    pub(super) fn quoted(&self, index: usize) -> Option<(char, &'t str)> {
        let word = self.at(index);
        let quote = word.chars().next()?;
        let inner = matches!(quote, '"' | '\'' | '`')
            .then(|| word[1..].strip_suffix(quote))
            .flatten()?;
        (!inner.is_empty()).then_some((quote, inner))
    }
}
