//! Where `x instanceof T` proves the type of `x`: the rest of its `&&` chain and the branch it
//! guards, or everything behind `if (!(x instanceof T)) return`. Both extraction paths report the
//! same guards; the grammar path finds them in the tree, the skim while it reads.

use crate::domain::facts::{Binding, NO_BYTE};

/// A guarded range is read for writes of its name at most this far.
const MAX_GUARDED_BYTES: usize = 1 << 16;

#[derive(Debug, Clone)]
pub(super) struct Guard {
    pub name: String,
    pub type_name: String,
    pub position: usize,
    pub line: u32,
    pub start: usize,
    pub end: usize,
}

impl Guard {
    /// The binding of the guarded range, which ends at the first write of the name.
    pub fn binding(self, source: &[u8], scope: Option<u32>) -> Option<Binding> {
        let end = self.end.min(self.start.saturating_add(MAX_GUARDED_BYTES));
        let guarded = source.get(self.start..end)?;
        // A write of `a` or `a.b` ends what is known of `a.b.c`.
        let end = memchr::memchr_iter(b'.', self.name.as_bytes())
            .chain(std::iter::once(self.name.len()))
            .filter_map(|length| first_write(guarded, &self.name.as_bytes()[..length]))
            .min()
            .map_or(end, |at| self.start + at);
        let visibility = u32::try_from(self.start).ok()?..u32::try_from(end).ok()?;
        (!visibility.is_empty()).then(|| Binding {
            scope,
            name: self.name.into(),
            type_name: self.type_name.into(),
            line: self.line,
            visibility: Some(visibility),
            value_byte: u32::try_from(self.position).unwrap_or(NO_BYTE),
            declared: true,
        })
    }
}

/// The first place that assigns the name or binds it anew: `x = ..`, `let x`, `[x] = ..`,
/// `{ a, x } = ..`, `for (x of ..)`, `catch (x)`.
fn first_write(text: &[u8], name: &[u8]) -> Option<usize> {
    let word =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'.' | 128..);
    memchr::memmem::find_iter(text, name).find(|&at| {
        let (before, rest) = (&text[..at], &text[at + name.len()..]);
        if before.last().is_some_and(|&byte| word(byte)) {
            return false;
        }
        let after = rest.trim_ascii_start();
        let before = before.trim_ascii_end();
        let keyword = |text: &[u8], keyword: &[u8]| {
            text.strip_suffix(keyword)
                .is_some_and(|rest| !rest.last().is_some_and(|&byte| word(byte)))
        };
        let caught = before
            .strip_suffix(b"(")
            .is_some_and(|before| keyword(before.trim_ascii_end(), b"catch"));
        let declared = [&b"let"[..], b"const", b"var"]
            .iter()
            .any(|declaration| keyword(before, declaration));
        let iterated = after.len() < rest.len()
            && [&b"of"[..], b"in"].iter().any(|loops| {
                after
                    .strip_prefix(*loops)
                    .is_some_and(|rest| !rest.first().is_some_and(|&byte| word(byte)))
            });
        caught || declared || iterated || assigns(after) || in_assigned_pattern(after)
    })
}

fn assigns(text: &[u8]) -> bool {
    text.first() == Some(&b'=') && !matches!(text.get(1), Some(b'=' | b'>'))
}

/// Whether the brackets around a name that `text` follows are the left side of an assignment
/// or of `for (.. of ..)`. A pattern longer than the limit counts as one.
fn in_assigned_pattern(text: &[u8]) -> bool {
    const MAX_PATTERN_BYTES: usize = 1024;
    if !matches!(text.first(), Some(b',' | b'}' | b']')) {
        return false;
    }
    let mut depth = 0usize;
    for (at, byte) in text.iter().enumerate().take(MAX_PATTERN_BYTES) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b']' | b'}' => {
                let after = text[at + 1..].trim_ascii_start();
                if assigns(after) || after.starts_with(b"of ") || after.starts_with(b"in ") {
                    return true;
                }
                if !matches!(after.first(), Some(b',' | b'}' | b']')) {
                    return false;
                }
            }
            b')' | b';' => return false,
            _ => {}
        }
    }
    text.len() > MAX_PATTERN_BYTES
}

/// Whether a type test of this expression can type it: `x`, `this.field` or `a.b.#c`.
pub(super) fn is_name_chain(text: &str) -> bool {
    text.chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '.' | '#'))
        && text != "this"
}

/// Guards of a syntax tree.
pub(super) fn guards(root: tree_sitter::Node, source: &[u8]) -> Vec<Guard> {
    const OPERATOR: &[u8] = b"instanceof";
    memchr::memmem::find_iter(source, OPERATOR)
        .filter_map(|at| {
            let operator = root.descendant_for_byte_range(at, at + OPERATOR.len())?;
            let test = operator
                .parent()
                .filter(|_| operator.kind() == "instanceof")
                .filter(|node| node.kind() == "binary_expression")?;
            let left = test
                .child_by_field_name("left")
                .filter(|node| matches!(node.kind(), "identifier" | "member_expression"))
                .filter(|node| node.utf8_text(source).is_ok_and(is_name_chain))?;
            let right = test
                .child_by_field_name("right")
                .filter(|node| node.kind() == "identifier")?;
            let (start, end) = guarded_range(test)?;
            Some(Guard {
                name: left.utf8_text(source).ok()?.to_owned(),
                type_name: right.utf8_text(source).ok()?.to_owned(),
                position: left.start_byte(),
                line: left.start_position().row as u32 + 1,
                start,
                end,
            })
        })
        .collect()
}

fn guarded_range(test: tree_sitter::Node) -> Option<(usize, usize)> {
    let mut end = test.end_byte();
    let mut negated = false;
    let mut node = test;
    while let Some(parent) = node.parent() {
        let is = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            "parenthesized_expression" => {}
            "binary_expression" => {
                let operator = parent.child_by_field_name("operator")?.kind();
                match (operator, negated) {
                    ("&&", false) => end = parent.end_byte(),
                    ("||", true) => {}
                    _ => break,
                }
            }
            "unary_expression"
                if !negated
                    && node.kind() == "parenthesized_expression"
                    && parent.child_by_field_name("operator")?.kind() == "!" =>
            {
                negated = true;
            }
            "ternary_expression" if !negated && is("condition") => {
                end = parent.child_by_field_name("consequence")?.end_byte();
                break;
            }
            "while_statement" if !negated && is("condition") => {
                end = parent.child_by_field_name("body")?.end_byte();
                break;
            }
            "if_statement" if is("condition") => {
                let consequence = parent.child_by_field_name("consequence")?;
                if !negated {
                    end = consequence.end_byte();
                    break;
                }
                let block = parent
                    .parent()
                    .filter(|block| matches!(block.kind(), "statement_block" | "program"))?;
                let leaves = parent.child_by_field_name("alternative").is_none()
                    && leaves_block(consequence);
                return leaves.then_some((consequence.end_byte(), block.end_byte()));
            }
            _ => break,
        }
        node = parent;
    }
    (!negated && end > test.end_byte()).then_some((test.end_byte(), end))
}

fn leaves_block(statement: tree_sitter::Node) -> bool {
    let mut walker = statement.walk();
    let last = if statement.kind() == "statement_block" {
        statement
            .named_children(&mut walker)
            .filter(|child| child.kind() != "comment")
            .last()
    } else {
        Some(statement)
    };
    last.is_some_and(|last| {
        matches!(
            last.kind(),
            "return_statement" | "throw_statement" | "continue_statement" | "break_statement"
        )
    })
}
