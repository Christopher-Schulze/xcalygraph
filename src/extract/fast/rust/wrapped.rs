//! Items inside of a macro that hands them on: `cfg_feature! { #![feature = "http1"] pub mod h1; }`,
//! `pin_project! { struct Pipe { .. } }`, `cfg_if! { if #[cfg(unix)] { .. } else { .. } }`. The
//! macro is emptied in place, so that both readers find the items where they stand.

use super::{Hooks, ItemCtx, Parser, Tok};

/// Macros that make something else of what looks like items: a value, or a static with another type.
const TRANSFORMING: [&str; 7] = [
    "macro_rules",
    "parse_quote",
    "quote",
    "quote_spanned",
    "task_local",
    "thread_local",
    "lazy_static",
];
/// Macros around macros that are opened.
const MAX_WRAPPERS: usize = 4;

/// The source with the macros around items emptied (`cfg_rt!{}` and blanks); `None` without one.
/// Every byte keeps its place.
pub fn unwrapped_items(source: &[u8], hooks: &Hooks) -> Option<Vec<u8>> {
    memchr::memmem::find(source, b"! {")?;
    let parser = Parser::new(source, hooks)?;
    let mut bytes = source.to_vec();
    parser.open_wrappers((0, parser.toks.len()), 0, &mut bytes);
    (bytes != source).then_some(bytes)
}

/// Whether the text is a list of items, at least one of them.
fn holds_items(text: &[u8], hooks: &Hooks) -> bool {
    let Some(mut parser) = Parser::new(text, hooks) else {
        return false;
    };
    let read = parser.parse_decl_list(ItemCtx::Top, false).is_some();
    let declares = !parser.defs.is_empty() || !parser.imports.is_empty();
    read && (declares || !parser.impls.is_empty() || !parser.item_macros.is_empty())
}

impl Parser<'_> {
    fn open_wrappers(&self, span: (usize, usize), depth: usize, bytes: &mut [u8]) {
        if depth > MAX_WRAPPERS {
            return;
        }
        let next = |from: usize| self.next_code(from).filter(|&tok| tok < span.1);
        let mut at = span.0;
        // `mod name {` holds items as the file does.
        let (mut starts, mut module) = (true, false);
        while let Some(tok) = next(at) {
            at = tok + 1;
            if self.is_punct(tok, b';') {
                (starts, module) = (true, false);
                continue;
            }
            if self.is_punct(tok, b'{') || self.is_punct(tok, b'(') || self.is_punct(tok, b'[') {
                let Some(close) = self.group_close(tok, span.1) else {
                    return;
                };
                if self.is_punct(tok, b'{') {
                    if module {
                        self.open_wrappers((tok + 1, close), depth, bytes);
                    }
                    (starts, module) = (true, false);
                }
                at = close + 1;
                continue;
            }
            if starts && let Some((bang, open)) = self.wrapper(tok, span.1) {
                let Some(close) = self.group_close(open, span.1) else {
                    return;
                };
                self.open_wrapper((tok, bang, open, close), depth, bytes);
                at = close + 1;
                continue;
            }
            module = self.is_word(tok, "mod") || module && self.toks[tok].kind == Tok::Word;
            starts = false;
        }
    }

    /// The `!` and `{` of `path::name! {` at the start of an item.
    fn wrapper(&self, first: usize, limit: usize) -> Option<(usize, usize)> {
        let mut name = first;
        while self.toks[name].kind == Tok::Word {
            let next = self.next_code(name + 1).filter(|&at| at < limit)?;
            if self.is_punct(next, b'!') {
                let open = self.next_code(next + 1).filter(|&at| at < limit)?;
                let taken = self.is_punct(open, b'{')
                    && open == next + 1
                    && !TRANSFORMING.contains(&self.tok_text(name));
                return taken.then_some((next, open));
            }
            name = self.next_code(self.path_separator_at(next)?)?;
        }
        None
    }

    fn open_wrapper(
        &self,
        (_, bang, open, close): (usize, usize, usize, usize),
        depth: usize,
        bytes: &mut [u8],
    ) {
        let (from, to) = (self.toks[bang].end as usize, self.toks[open].start as usize);
        if from == to || bytes[from..to].iter().any(|byte| *byte != b' ') {
            return;
        }
        let Some(groups) = self.item_groups(open + 1, close) else {
            return;
        };
        let start = self.toks[open].end as usize;
        let mut body = bytes[start..self.toks[close].start as usize].to_vec();
        for token in &self.toks[open + 1..close] {
            let kept = groups
                .iter()
                .any(|&(first, last)| self.toks[first].start <= token.start && token.start < last);
            if !kept {
                let range = token.start as usize - start..token.end as usize - start;
                for byte in &mut body[range] {
                    if *byte != b'\n' {
                        *byte = b' ';
                    }
                }
            }
        }
        if !holds_items(&body, self.hooks) {
            return;
        }
        bytes[start..start + body.len()].copy_from_slice(&body);
        bytes[to - 1..to + 1].copy_from_slice(b"{}");
        bytes[self.toks[close].start as usize] = b' ';
        for (first, last) in groups {
            let end = self.toks.partition_point(|token| token.start < last);
            self.open_wrappers((first, end), depth + 1, bytes);
        }
    }

    /// First token and end byte of each list of items in the braces of a macro: all behind
    /// `#![..]`, or the branches of `if #[cfg(..)] { .. } else { .. }`.
    fn item_groups(&self, first: usize, close: usize) -> Option<Vec<(usize, u32)>> {
        let next = |from: usize| self.next_code(from).filter(|&tok| tok < close);
        let mut at = next(first)?;
        while self.is_punct(at, b'#')
            && let Some(mark) = next(at + 1).filter(|&mark| self.is_punct(mark, b'!'))
        {
            let open = next(mark + 1).filter(|&open| self.is_punct(open, b'['))?;
            at = next(self.group_close(open, close)? + 1)?;
        }
        if !self.is_word(at, "if") {
            return Some(vec![(at, self.toks[close].start)]);
        }
        let mut groups = Vec::new();
        loop {
            if self.is_word(at, "if") {
                let mark = next(at + 1).filter(|&mark| self.is_punct(mark, b'#'))?;
                let open = next(mark + 1).filter(|&open| self.is_punct(open, b'['))?;
                at = next(self.group_close(open, close)? + 1)?;
            }
            if !self.is_punct(at, b'{') {
                return None;
            }
            let end = self.group_close(at, close)?;
            if let Some(inner) = self.next_code(at + 1).filter(|&inner| inner < end) {
                groups.push((inner, self.toks[end].start));
            }
            let Some(more) = next(end + 1) else {
                return Some(groups);
            };
            at = next(more + 1).filter(|_| self.is_word(more, "else"))?;
        }
    }
}
