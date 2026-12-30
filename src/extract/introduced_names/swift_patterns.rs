//! What the names of a Swift pattern hold: `let (cat, dog) = pair`, `for (_, dog) in dogs`,
//! `case .dog(let dog, name: _)`, `case let dog as Dog`. `crate::resolve::flow` follows the paths.

use super::{LONGEST_SEARCH, Names};
use crate::domain::facts;

impl Names<'_> {
    /// The value of the name at a token of a pattern.
    pub(super) fn pattern_value(&self, at: usize) -> Option<String> {
        let code = &self.code;
        let value = |path: String| Some(format!("{}{path}", facts::TYPEOF_PREFIX));
        // `case let dog as Dog`, `catch let error as Late`
        if code.before(at, 1) == "let" && code.at(at + 1) == "as" {
            return self.pattern_type(at + 2);
        }
        let open = self.inside[at];
        if open >= at || code.at(open) != "(" {
            return None;
        }
        let part = (open + 1..at)
            .take(LONGEST_SEARCH)
            .filter(|&sign| code.at(sign) == "," && self.inside[sign] == open)
            .count();
        let named = code.before(open, 1);
        // `case .dog(let dog)`, `case let Pet.dog(dog)`
        if code.is_word(open.checked_sub(1)?) && code.before(open, 2) == "." {
            let step = format!("{}{named}:{part}", facts::STEP_CASE);
            return value(format!("{}.{step}", self.subject(open)?));
        }
        let step = format!("{}{part}", facts::STEP_PART);
        let close = code.behind(open);
        match named {
            // `let (cat, dog) = pair`
            "let" | "var" if code.at(close) == "=" => {
                if let Some(made) = self.tuple_item(close + 1, part) {
                    return value(made);
                }
                value(format!("{}.{step}", self.path_at(close + 1)?))
            }
            "for" if code.at(close) == "in" => value(format!(
                "{}.{}.{step}",
                self.path_at(close + 1)?,
                facts::STEP_ITEM
            )),
            _ => None,
        }
    }

    /// The plain type name at a token.
    fn pattern_type(&self, first: usize) -> Option<String> {
        let mut last = first;
        while self.code.is_word(last) && self.code.at(last + 1) == "." {
            last += 2;
        }
        let text = self
            .code
            .text
            .get(self.code.start(first)..self.behind(last))?;
        let plain = self.code.is_word(last) && text.starts_with(char::is_uppercase);
        plain.then(|| text.to_owned())
    }

    /// `Dog()` of `(Cat(), Dog())` for 1.
    fn tuple_item(&self, open: usize, part: usize) -> Option<String> {
        if self.code.at(open) != "(" {
            return None;
        }
        let item = self.code.arguments(open).into_iter().nth(part)?;
        let first = item.start + 2 * usize::from(self.code.at(item.start + 1) == ":");
        let end = self.path_end(first)?;
        (end == item.end)
            .then(|| self.path_text(first, end))
            .flatten()
    }

    /// The value that the pattern with the bracket `open` is compared with.
    fn subject(&self, open: usize) -> Option<String> {
        let code = &self.code;
        let mut at = open;
        // Back to `case`.
        for _ in 0..LONGEST_SEARCH {
            at = at.checked_sub(1)?;
            match code.at(at) {
                "case" => break,
                "{" | "}" | ";" | ":" => return None,
                _ => {}
            }
        }
        if code.at(at) != "case" {
            return None;
        }
        match code.before(at, 1) {
            "if" | "guard" | "while" | "," => {
                let close = code.behind(open);
                let sign = close + usize::from(code.at(close) == "?");
                (code.at(sign) == "=").then(|| self.path_at(sign + 1))?
            }
            "for" => {
                let close = code.behind(open);
                let list = (code.at(close) == "in").then(|| self.path_at(close + 1))??;
                Some(format!("{list}.{}", facts::STEP_ITEM))
            }
            _ => {
                // `switch pet {`
                let brace = self.inside[at];
                let mut word = brace;
                for _ in 0..LONGEST_SEARCH {
                    word = word.checked_sub(1)?;
                    match code.at(word) {
                        "switch" => {
                            let end = self.path_end(word + 1)?;
                            return (end == brace)
                                .then(|| self.path_text(word + 1, end))
                                .flatten();
                        }
                        "{" | "}" | ";" => return None,
                        _ => {}
                    }
                }
                None
            }
        }
    }

    fn path_at(&self, first: usize) -> Option<String> {
        let end = self.path_end(first)?;
        self.path_text(first, end)
    }

    /// Behind the names, calls and elements joined by dots that start at a token.
    fn path_end(&self, first: usize) -> Option<usize> {
        let code = &self.code;
        let mut at = first;
        while matches!(code.at(at), "try" | "await") {
            at += 1 + usize::from(matches!(code.at(at + 1), "?" | "!"));
        }
        for _ in 0..LONGEST_SEARCH {
            if !code.is_word(at) {
                return None;
            }
            at += 1;
            while matches!(code.at(at), "(" | "[") && self.joined(at - 1) {
                at = code.behind(at);
            }
            while matches!(code.at(at), "?" | "!") && self.joined(at - 1) {
                at += 1;
            }
            if code.at(at) != "." {
                return Some(at);
            }
            at += 1;
        }
        None
    }

    fn path_text(&self, first: usize, end: usize) -> Option<String> {
        const LONGEST: usize = 160;
        let text = self
            .code
            .text
            .get(self.code.start(first)..self.behind(end - 1))?;
        let text = facts::normalize_space(text);
        (text.len() <= LONGEST && !text.contains(['"', '{'])).then(|| text.to_string())
    }
}
