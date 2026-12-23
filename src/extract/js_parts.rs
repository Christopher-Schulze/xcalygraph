//! Names a JavaScript or TypeScript pattern takes out of a value: `const { disk } = host` reads
//! `host.disk`, so `disk` has its type and `disk()` calls it.

use crate::domain::facts::{self, Ref, RefKind};
use crate::domain::hash::{FastMap, FastSet};
use std::ops::Range;

/// One `key` or `key: name` of an object pattern without a default value.
pub(super) struct Part {
    pub name: String,
    pub key: String,
    /// Byte of the bound name.
    pub position: usize,
    pub visible: Option<Range<u32>>,
    pub owner: Owner,
    /// `let` and `var` may hold another function later.
    pub fixed: bool,
}

#[derive(Clone)]
pub(super) enum Owner {
    /// Expression or type name the parts are members of.
    Named(String),
    /// `{ disk: Disk }`: the pattern's own object type.
    Object(String),
}

/// The part a bound name of the syntax tree is.
pub(super) fn part(path: &str, name: tree_sitter::Node, source: &[u8]) -> Option<Part> {
    let text = |node: tree_sitter::Node| node.utf8_text(source).unwrap_or_default();
    let (key, pattern) = match name.kind() {
        "shorthand_property_identifier_pattern" => (name, name.parent()?),
        "identifier" => {
            let pair = name.parent().filter(|pair| pair.kind() == "pair_pattern")?;
            let key = pair.child_by_field_name("key")?;
            (key.kind() == "property_identifier").then_some((key, pair.parent()?))?
        }
        _ => return None,
    };
    let holder = (pattern.kind() == "object_pattern").then(|| pattern.parent())??;
    let field = match holder.kind() {
        "variable_declarator" => "name",
        "required_parameter" | "optional_parameter" => "pattern",
        _ => return None,
    };
    if holder.child_by_field_name(field) != Some(pattern) {
        return None;
    }
    let annotation = holder
        .child_by_field_name("type")
        .and_then(|annotation| annotation.named_child(0))
        .map(text);
    let value = (field == "name")
        .then(|| holder.child_by_field_name("value"))
        .flatten()
        .map(text);
    Some(Part {
        name: text(name).to_owned(),
        key: text(key).to_owned(),
        position: name.start_byte(),
        visible: super::bindings::visibility(path, holder),
        owner: owner(path, annotation, value)?,
        fixed: field == "pattern"
            || holder
                .parent()
                .and_then(|list| list.child(0))
                .is_some_and(|word| text(word) == "const"),
    })
}

/// What a pattern reads from, by its annotation or else its value.
pub(super) fn owner(path: &str, annotation: Option<&str>, value: Option<&str>) -> Option<Owner> {
    let Some(annotation) = annotation else {
        return expression(value?).map(Owner::Named);
    };
    let annotation = annotation.trim();
    if annotation.starts_with('{') && annotation.ends_with('}') {
        return Some(Owner::Object(annotation.to_owned()));
    }
    super::engine::declared_type(path, annotation)
        .filter(|name| name.split('.').all(word))
        .map(Owner::Named)
}

fn word(text: &str) -> bool {
    !text.is_empty() && !text.starts_with(|ch: char| ch.is_ascii_digit()) && text.chars().all(named)
}

fn named(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$')
}

/// A receiver expression without its arguments: `await api.open<T>(x).next` is `api.open().next`.
fn expression(value: &str) -> Option<String> {
    let value = value.trim();
    let text = match value.strip_prefix("await ") {
        // Only a call is known to give the value its promise holds.
        Some(call) => call.trim_start().strip_suffix(')').map(|_| call.trim())?,
        None => value,
    };
    let (text, mut out) = match text.strip_prefix("new ") {
        Some(constructor) => (constructor.trim_start(), String::from("new ")),
        None => (text, String::new()),
    };
    if !text.starts_with(|ch: char| named(ch) && !ch.is_ascii_digit()) {
        return None;
    }
    let mut position = 0;
    while let Some(ch) = text[position..].chars().next() {
        let rest = &text[position + ch.len_utf8()..];
        match ch {
            '(' | '<' => {
                position = closed(text, position)?;
                if ch == '(' {
                    if matches!(out.as_str(), "require" | "import") {
                        return None;
                    }
                    out.push_str("()");
                } else if !text[position..].starts_with('(') {
                    return None;
                }
                continue;
            }
            '.' | '!' => out.push(ch),
            '?' if rest.starts_with('.') => out.push(ch),
            _ if ch.is_whitespace() && rest.trim_start().starts_with(['.', '?']) => {}
            _ if named(ch) => out.push(ch),
            _ => return None,
        }
        if out.len() > facts::QUALIFIER_TEXT_BUDGET {
            return None;
        }
        position += ch.len_utf8();
    }
    Some(out)
}

/// Position behind the bracket that closes the one at `open`.
fn closed(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut quote = None;
    let mut position = open;
    while let Some(&byte) = bytes.get(position) {
        match (quote, byte) {
            (Some(_), b'\\') => position += 1,
            (Some(mark), _) if mark == byte => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'' | b'`') => quote = Some(byte),
            (None, b'(' | b'[' | b'{' | b'<') => depth += 1,
            (None, b'>') if position > 0 && bytes[position - 1] == b'=' => {}
            (None, b')' | b']' | b'}' | b'>') => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(position + 1);
                }
            }
            _ => {}
        }
        position += 1;
    }
    None
}

impl Part {
    /// Type of the bound name, as a binding states it.
    pub(super) fn type_name(&self, path: &str) -> Option<String> {
        match &self.owner {
            Owner::Named(owner) => Some(format!("{}{owner}.{}", facts::TYPEOF_PREFIX, self.key)),
            Owner::Object(members) => {
                let member = crate::domain::typescript_text::member_type(members, &self.key)?;
                super::engine::declared_type(path, member).filter(|name| name.split('.').all(word))
            }
        }
    }
}

/// A bound name of the file.
pub(super) struct Bound<'n> {
    pub name: &'n str,
    pub position: usize,
    /// It is a symbol, which its calls reach.
    pub symbol: bool,
}

/// Patterns looked at behind the last one that starts before a call; enough for nested functions.
const NESTED_PATTERNS: usize = 32;

/// Calls of names that patterns bind.
pub(super) struct Calls<'a> {
    /// By name, in the order in which they become visible.
    parts: FastMap<&'a str, Vec<(Range<usize>, &'a Part)>>,
    /// Places of the parts that are symbols: their calls reach them when the owner is unknown.
    symbols: FastSet<usize>,
}

impl<'a> Calls<'a> {
    /// A bound name that is no part and stands where a part is visible may hide it: calls of that
    /// part stay unread.
    pub(super) fn new<'n>(parts: &'a [Part], bound: impl Iterator<Item = Bound<'n>>) -> Self {
        let mut named: FastMap<&str, Vec<(Range<usize>, &Part)>> = FastMap::default();
        for part in parts {
            if let (true, Owner::Named(_), Some(visible)) = (part.fixed, &part.owner, &part.visible)
            {
                let visible = visible.start as usize..visible.end as usize;
                named.entry(&part.name).or_default().push((visible, part));
            }
        }
        let mut taken: Vec<usize> = parts.iter().map(|part| part.position).collect();
        taken.sort_unstable();
        let mut others: FastMap<&str, Vec<usize>> = FastMap::default();
        let mut symbols: FastSet<usize> = FastSet::default();
        for other in bound {
            if taken.binary_search(&other.position).is_ok() {
                if other.symbol {
                    symbols.insert(other.position);
                }
            } else if let Some((&name, _)) = named.get_key_value(other.name) {
                others.entry(name).or_default().push(other.position);
            }
        }
        for (name, parts) in &mut named {
            if let Some(positions) = others.get_mut(name) {
                positions.sort_unstable();
                parts.retain(|(visible, _)| {
                    let after = positions.partition_point(|&position| position < visible.start);
                    positions
                        .get(after)
                        .is_none_or(|&position| position >= visible.end)
                });
            }
            parts.sort_by_key(|(visible, _)| visible.start);
        }
        Self {
            parts: named,
            symbols,
        }
    }

    /// Turn `spin()` into `host.spin()` for `const { spin } = host`; the identity of the reference.
    pub(super) fn qualify(&self, reference: &mut Ref, position: usize) -> Option<String> {
        if reference.kind != RefKind::Call || reference.qualifier.is_some() {
            return None;
        }
        let parts = self.parts.get(reference.name.as_str())?;
        let after = parts.partition_point(|(visible, _)| visible.start <= position);
        let nearest = parts[..after]
            .iter()
            .rev()
            .take(NESTED_PATTERNS)
            .find(|(visible, _)| position < visible.end);
        let (_, part) = nearest?;
        let Owner::Named(owner) = &part.owner else {
            return None;
        };
        let identity = if self.symbols.contains(&part.position) {
            format!("{}{}", facts::JS_PART_SYMBOL_IDENTITY, part.name)
        } else {
            facts::JS_PART_IDENTITY.to_owned()
        };
        reference.name = part.key.as_str().into();
        reference.qualifier = Some(owner.as_str().into());
        Some(identity)
    }
}
