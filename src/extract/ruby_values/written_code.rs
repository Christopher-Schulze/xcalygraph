//! Methods in a text that a class runs: `class_eval <<-RUBY` with `def #{name}` in a loop over
//! names, and the call that such a method hands on to.

use super::{LONGEST_CALL, MOST_NAMES, Made, MadeName, Making, Scopes, Spans, Tok, Words};
use crate::domain::facts::{Facts, RUBY_LISTED};

/// Around the number of a variable in the text.
const VARIABLE: char = '\u{1}';

/// A text with its variables, and where its pieces start.
#[derive(Default)]
struct Code<'t> {
    text: String,
    /// Token and change of each variable: `name.downcase`.
    variables: Vec<(usize, &'t str)>,
    /// The place in the text and the line of each piece.
    lines: Vec<(usize, u32)>,
}

impl Code<'_> {
    fn line(&self, at: usize) -> u32 {
        let piece = self.lines.partition_point(|(start, _)| *start <= at);
        let Some(&(start, line)) = piece.checked_sub(1).and_then(|piece| self.lines.get(piece))
        else {
            return 1;
        };
        line + self.text[start..at].matches('\n').count() as u32
    }
}

impl<'t> Words<'t> {
    pub(super) fn written_methods(
        &self,
        spans: &Spans,
        scopes: &Scopes<'_>,
        making: &mut Making,
        facts: &mut Facts,
    ) {
        for at in 0..self.tokens.len() {
            let own = at < 2 || self.at(at - 1) != "." || self.at(at - 2) == "self";
            if !matches!(self.at(at), "class_eval" | "module_eval") || !own {
                continue;
            }
            let argument = at + 1 + usize::from(self.at(at + 1) == "(");
            let Some(code) = self.code(argument) else {
                continue;
            };
            let mut start = 0;
            for line in code.text.split_inclusive('\n') {
                let blank = line.len() - line.trim_start().len();
                let head = line.trim_start().trim_start_matches(['"', '\'']);
                let head = head.strip_prefix("def ");
                if let Some((name, signature)) = head.and_then(|head| self.written(&code, head)) {
                    let made = Made {
                        name,
                        signature: Some(&signature),
                        line: code.line(start + blank),
                    };
                    self.make(at, made, (spans, scopes), making, facts);
                }
                start += line.len();
            }
        }
    }

    /// The text at a token: `"..."`, `%{..}` or the lines behind `<<-RUBY`.
    fn code(&self, argument: usize) -> Option<Code<'t>> {
        let first = self.at(argument);
        let text = matches!(self.tokens.get(argument)?.kind, Tok::Str | Tok::RawStr);
        if !text || first.starts_with("%w") || first.starts_with("%i") {
            return None;
        }
        let lines = first.starts_with("<<");
        let mut at = argument + usize::from(lines);
        let mut code = Code::default();
        loop {
            // Behind a variable the piece starts with its bracket.
            let piece = self.at(at);
            let piece = match code.variables.is_empty() {
                true => piece,
                false => piece.strip_prefix('}').unwrap_or(piece),
            };
            code.lines
                .push((code.text.len(), self.tokens.get(at)?.line));
            let Some(open) = piece.strip_suffix("#{") else {
                // The quote or the word behind the last line is no code.
                code.text.push_str(piece);
                return Some(code);
            };
            code.text.push_str(open);
            let changed = self.at(at + 2) == "." && self.is_word(at + 3);
            let change = if changed { self.at(at + 3) } else { "" };
            code.text.push(VARIABLE);
            code.text.push_str(&code.variables.len().to_string());
            code.text.push(VARIABLE);
            code.variables.push((at + 1, change));
            if code.variables.len() > MOST_NAMES * MOST_NAMES {
                return None;
            }
            at = (at + 1..self.tokens.len())
                .take(LONGEST_CALL)
                .find(|&end| self.at(end).starts_with('}') && self.at(end) != "}")?;
        }
    }

    /// The name and the head of a method that a line of the text declares.
    fn written<'c>(&self, code: &Code<'c>, head: &'c str) -> Option<(MadeName<'c>, String)> {
        let (own, head) = match head.strip_prefix("self.") {
            Some(head) => ("self.", head),
            None => ("", head),
        };
        let end = head
            .find(|ch: char| matches!(ch, '(' | ';' | '"' | '\'') || ch.is_whitespace())
            .unwrap_or(head.len());
        let (name, rest) = head.split_at(end);
        let parts: Vec<&str> = name.split(VARIABLE).collect();
        let name = match parts.as_slice() {
            [""] => return None,
            &[name] => (name, None, ""),
            &[before, number, behind] => {
                let &(token, change) = code.variables.get(number.parse::<usize>().ok()?)?;
                let end = token + 1 + 2 * usize::from(!change.is_empty());
                let plain = self.is_word(token) && self.at(end).starts_with('}');
                plain.then_some((before, Some((token, change)), behind))?
            }
            _ => return None,
        };
        let close = rest.starts_with('(').then(|| rest.find(')')).flatten();
        let parameters = close.map_or("", |close| &rest[..=close]);
        (!parameters.contains(VARIABLE))
            .then(|| (name, format!("def {own}{RUBY_LISTED}{parameters}")))
    }
}
