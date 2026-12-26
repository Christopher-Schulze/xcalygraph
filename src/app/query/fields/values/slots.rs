//! Syntactic writes to individual entries before a local aggregate is stored.
//! A copied sibling or a rebound alias cannot supply an earlier entry.
use super::{Binding, Helper, assigned, binding, expression, may_bind};
use std::collections::BTreeMap;
use tree_sitter::Node;

const LOOKBACK: usize = 32;
const MAX_ENTRIES: usize = 8;

/// Keep integer offsets distinct from strings. Accept only unescaped
/// literal keys so two spellings cannot silently shadow one another.
fn projection<'s>(node: Node<'_>, source: &'s str) -> Option<(&'s str, &'s str)> {
    let (base, key) = match node.kind() {
        "subscript" if node.named_child_count() == 2 => ("value", "subscript"),
        "subscript_expression" => ("object", "index"),
        "member_expression" => ("object", "property"),
        _ => return None,
    };
    let object = node.child_by_field_name(base)?;
    if object.kind() != "identifier" {
        return None;
    }
    let field = node.child_by_field_name(key)?;
    let raw = expression(field, source)?;
    let slot = match field.kind() {
        "integer" | "number" if raw.bytes().all(|b| b.is_ascii_digit()) => raw,
        "property_identifier" => raw,
        "string" if !raw.contains('\\') && raw.len() > 2 => {
            let name = raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?;
            if !name.starts_with(|c: char| c.is_alphabetic() || c == '_')
                || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
            {
                return None;
            }
            name
        }
        _ => return None,
    };
    Some((expression(object, source)?, slot))
}

pub(super) fn evidence<'t>(
    value: Node<'t>,
    source: &str,
    params: Node<'t>,
    calls: &BTreeMap<usize, Helper<'_>>,
) -> Option<String> {
    let input = match value.kind() {
        "dictionary" | "object" if value.named_child_count() == 1 => {
            let pair = value.named_child(0)?;
            if pair.kind() != "pair"
                || !matches!(
                    pair.child_by_field_name("key")?.kind(),
                    "string" | "property_identifier"
                )
            {
                return None;
            }
            pair.child_by_field_name("value")?
        }
        _ => value,
    };
    let (name, focus) = if input.kind() == "identifier" {
        (expression(input, source)?, None)
    } else {
        let (name, key) = projection(input, source)?;
        (name, Some(key))
    };
    let mut statement = value;
    for _ in 0..8 {
        if matches!(statement.parent()?.kind(), "block" | "statement_block") {
            break;
        }
        statement = statement.parent()?;
    }
    if !matches!(statement.parent()?.kind(), "block" | "statement_block") {
        return None;
    }
    let mut prior = smallvec::SmallVec::<[Node<'_>; LOOKBACK]>::new();
    for _ in 0..LOOKBACK {
        let Some(prev) = statement.prev_named_sibling() else {
            break;
        };
        statement = prev;
        if !prev.is_extra() {
            prior.push(prev);
        }
    }
    // A direct alias is evidence only from its assignment to its rebind.
    let mut aliases = BTreeMap::new();
    let mut writes = BTreeMap::new();
    let mut origin = None;
    let mut choice = None;
    for stmt in prior.into_iter().rev() {
        let text = &source[stmt.byte_range()];
        if !text.contains(name) && !aliases.keys().any(|alias: &&str| text.contains(*alias)) {
            continue;
        }
        if stmt.kind() == "if_statement"
            && aliases.is_empty()
            && choice.is_none()
            && let Some(key) = focus
            && let Some(&(None, prior)) = writes.get(key)
            && let Some(alternatives) = overwrite(stmt, source, name, key, prior)
        {
            choice = Some(alternatives);
            continue;
        }
        if let Some((target, rhs)) = assigned(stmt)
            && !may_bind(rhs)
        {
            let left = &source[target.byte_range()];
            let right = &source[rhs.byte_range()];
            if target.kind() == "identifier" {
                if left == name {
                    aliases.clear();
                    writes.clear();
                    choice = None;
                    origin = Some(stmt);
                    continue;
                }
                if rhs.kind() == "identifier" && right == name {
                    aliases.insert(left, stmt);
                    continue;
                }
                if !right.contains(name) && !aliases.keys().any(|a| right.contains(*a)) {
                    aliases.remove(left);
                    continue;
                }
            }
            if let Some((object, key)) = projection(target, source)
                && (object == name || aliases.contains_key(object))
                && !right.contains(name)
                && !aliases.keys().any(|a| right.contains(*a))
            {
                if focus.is_none_or(|wanted| wanted == key) {
                    choice = None;
                    writes.insert(key, (aliases.get(object).copied(), stmt));
                    if writes.len() > MAX_ENTRIES {
                        return None;
                    }
                }
                continue;
            }
        }
        // A dynamic index, branch, escape or opaque call can invalidate any slot.
        writes.clear();
        choice = None;
        origin = None;
        aliases.clear();
    }
    if writes.is_empty() {
        return None;
    }
    let mut selected: Vec<_> = writes
        .into_values()
        .flat_map(|(alias, site)| alias.into_iter().chain([site]))
        .collect();
    selected.sort_unstable_by_key(Node::start_byte);
    selected.dedup();
    let mut detail = String::from(" <- writes");
    if let Some(site) = origin {
        detail.push_str(&format!(
            " :{} {}",
            site.start_position().row + 1,
            expression(site, source)?
        ));
    } else {
        detail.push_str(" ?");
    }
    if let Some(choice) = choice {
        detail.push_str(&choice);
        return Some(detail);
    }
    for site in selected {
        detail.push_str(&format!(
            " :{} {}",
            site.start_position().row + 1,
            expression(site, source)?
        ));
        if let Some((target, rhs)) = assigned(site)
            && target.kind() != "identifier"
            && rhs.kind() == "identifier"
            && let Some(Binding::Write(local, init)) =
                binding(rhs, params, &source[rhs.byte_range()], source, calls)
            && let Some(text) = expression(init, source)
        {
            detail.push_str(&format!(
                " <- :{} {} = {text}",
                local.start_position().row + 1,
                &source[local.byte_range()]
            ));
        }
    }
    Some(detail)
}

/// One optional write to the same entry. Keep the prior write on the
/// opposite arm, never join an alias, computed key or opaque mutation.
fn overwrite(
    branch: Node<'_>,
    source: &str,
    name: &str,
    key: &str,
    prior: Node<'_>,
) -> Option<String> {
    let guard = branch.child_by_field_name("condition")?;
    let block = branch.child_by_field_name("consequence")?;
    if guard.kind() != "identifier"
        || block.named_child_count() != 1
        || branch.child_by_field_name("alternative").is_some()
    {
        return None;
    }
    let site = block.named_child(0)?;
    let (left, right) = assigned(site)?;
    if projection(left, source)? != (name, key)
        || may_bind(right)
        || source[right.byte_range()].contains(name)
    {
        return None;
    }
    Some(format!(
        " ?if :{} {} then :{} {} else :{} {}",
        branch.start_position().row + 1,
        expression(guard, source)?,
        site.start_position().row + 1,
        expression(site, source)?,
        prior.start_position().row + 1,
        expression(prior, source)?
    ))
}
