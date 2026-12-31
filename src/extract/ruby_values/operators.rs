//! Calls written as signs: `rows << row`, `self == other`, `row[key]`, `row[key] = 1`.

use super::{NO_ARITY, Scopes, Tok, Words, value};
use crate::domain::facts::{Facts, RefKind};

/// Signs that classes declare, longest first. `|` and `&` have other meanings too often.
const SIGNS: [&str; 13] = [
    "<=>", "===", "<<", "==", "=~", "!=", "<=", ">=", "+", "-", "*", "/", "%",
];

impl<'t> Words<'t> {
    pub(super) fn operators(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut at = 1;
        while at < self.tokens.len() {
            let Some((name, arity, behind)) = self.sign(at) else {
                at += 1;
                continue;
            };
            if let Some(receiver) = self.object_of_sign(at) {
                let token = self.tokens[at];
                let scope = scopes.at(token.start as usize);
                let mut call = value(name, Some(receiver), scope, token.line, token.start);
                call.kind = RefKind::Call;
                call.arity = arity;
                // `row[key] ||= 1` reads and writes.
                if name == "[]"
                    && let Some(close) = self.behind(at)
                    && self.assigns(close)
                {
                    let mut setter = call.clone();
                    setter.name = "[]=".into();
                    setter.arity = arity.saturating_add(1);
                    let plain = self.at(close) == "=";
                    facts.refs.push(setter);
                    if plain {
                        at = behind;
                        continue;
                    }
                }
                facts.refs.push(call);
            }
            at = behind;
        }
    }

    /// Whether `=`, `||=` or `+=` stands at a token.
    fn assigns(&self, at: usize) -> bool {
        let sign = match (self.at(at), self.at(at + 1)) {
            ("=", _) => at,
            ("|", "|") | ("&", "&") | ("<", "<") => at + 2,
            ("+" | "-" | "*" | "/", _) => at + 1,
            _ => return false,
        };
        self.at(sign) == "=" && !matches!(self.at(sign + 1), "=" | "~" | ">")
    }

    /// The method that the sign at a token calls, the number of its arguments and the token behind.
    fn sign(&self, at: usize) -> Option<(&'static str, u8, usize)> {
        let word = self.at(at);
        if word == "[" {
            // `puts [1]` gives a list to a method.
            return self.joined(at - 1).then(|| ("[]", self.items(at), at + 1));
        }
        if !matches!(word, "<" | "=" | "!" | ">" | "+" | "-" | "*" | "/" | "%") {
            return None;
        }
        let glued = |sign: &str| {
            sign.char_indices().all(|(offset, ch)| {
                self.at(at + offset).chars().eq([ch])
                    && (offset == 0 || self.joined(at + offset - 1))
            })
        };
        let sign = SIGNS.into_iter().find(|sign| glued(sign))?;
        let behind = at + sign.len();
        // `rows += 1` is `rows + 1`; `a => b` and `-> {}` are something else.
        let next = self.at(behind);
        if matches!(sign, "+" | "-" | "*" | "/" | "%")
            && (next == "=" || next == ">" || next == sign)
            || self.at(at - 1) == "=" && self.joined(at - 1)
        {
            return None;
        }
        // `load *rows`, `add -1`
        if self.joined(at - 1) != self.joined(behind - 1) {
            return None;
        }
        Some((if sign == "!=" { "==" } else { sign }, 1, behind))
    }

    fn items(&self, open: usize) -> u8 {
        let Some(end) = self.behind(open) else {
            return NO_ARITY;
        };
        let (mut count, mut at) = (0_u8, open + 1);
        let mut filled = false;
        while at + 1 < end {
            match self.at(at) {
                "," => {
                    count = count.saturating_add(1);
                    filled = false;
                }
                "\n" => {}
                "*" if !filled => return NO_ARITY,
                _ => filled = true,
            }
            at = match self.at(at) {
                "(" | "[" | "{" => self.behind(at).unwrap_or(end),
                _ => at + 1,
            };
        }
        count + u8::from(filled)
    }

    /// The object in front of a sign, if the sign takes nothing else: `a + b << c` is no `b << c`.
    fn object_of_sign(&self, at: usize) -> Option<&str> {
        let last = self.tokens.get(at - 1)?;
        if !(last.kind == Tok::Word && self.is_value(at - 1)
            || matches!(self.at(at - 1), ")" | "]"))
        {
            return None;
        }
        let first = self.receiver_start(at)?;
        let alone = first == 0
            || self.starts_value(first)
            || matches!(self.at(first - 1), "return" | "elsif" | "when" | "\\")
            // `puts row << 1`
            || self.is_word(first - 1) && !self.joined(first - 1);
        let whole = self.at(first.saturating_sub(1)) != "+";
        (alone && whole && self.at(first) != "defined?").then(|| self.receiver(at))?
    }

    /// A name that holds something, no word of the language.
    fn is_value(&self, at: usize) -> bool {
        self.at(at) == "self" || !super::KEYWORDS.contains(&self.at(at)) || !self.is_keyword(at)
    }
}
