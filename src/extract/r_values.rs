//! What the references of an R file mean beyond their names: objects of classes and dispatch.

use crate::domain::facts::{self, Facts, NO_ARITY, NO_BYTE, RefKind};

pub(super) fn add(source: &str, spans: &[(usize, usize)], facts: &mut Facts) {
    // `mday <- day <- function(x)`: `day` is as visible as `mday`.
    for at in 0..facts.symbols.len() {
        let Some(outer) = facts.symbols[at].parent.map(|outer| outer as usize) else {
            continue;
        };
        let between = spans
            .get(outer)
            .zip(spans.get(at))
            .and_then(|(outer, inner)| source.get(outer.0..inner.0));
        let again = between
            .and_then(|text| {
                let name = facts.symbols[outer].name.as_str();
                text.strip_prefix(name)
            })
            .is_some_and(|text| matches!(text.trim(), "<-" | "="));
        if again {
            facts.symbols[at].parent = facts.symbols[outer].parent;
        }
    }
    for symbol in &mut facts.symbols {
        if let Some(name) = quoted(&symbol.name) {
            symbol.name = name.into();
        }
    }
    for reference in &mut facts.refs {
        let written = reference.name.len();
        if let Some(name) = quoted(&reference.name) {
            reference.name = name.into();
        }
        if reference.kind != RefKind::Call || reference.byte == NO_BYTE {
            continue;
        }
        // `day(x) <- 5` calls the function `day<-`.
        let assigned = source
            .get(reference.byte as usize + written..)
            .filter(|_| reference.qualifier.is_none())
            .and_then(|rest| closing(rest).map(|end| rest[end..].trim_start()))
            .is_some_and(|rest| rest.starts_with("<-"));
        if assigned {
            reference.name = format!("{}<-", reference.name).into();
        }
        // Arguments with a default are left out, so their number picks nothing.
        reference.arity = NO_ARITY;
        match reference.qualifier.as_deref() {
            // `Person$new("a")` makes a `Person`.
            Some(class) if reference.name == *"new" && is_name(class) => {
                reference.name = class.into();
                reference.qualifier = None;
            }
            // `private$load()` is another method of the object.
            Some("private") => reference.qualifier = Some("self".into()),
            // `UseMethod("format")` runs a method of the generic function.
            None if source
                .get(..reference.byte as usize)
                .is_some_and(names_generic) =>
            {
                reference.qualifier = Some(facts::R_DISPATCH.into());
            }
            _ => {}
        }
    }
}

/// `day<-` of the name written as "`day<-`".
fn quoted(name: &str) -> Option<String> {
    let inside = name.strip_prefix('`')?.strip_suffix('`')?;
    Some(inside.to_owned())
}

/// The place behind the arguments of a call on one line: `(x, "a)")`.
fn closing(text: &str) -> Option<usize> {
    if !text.starts_with('(') {
        return None;
    }
    let (mut depth, mut quote) = (0usize, None);
    for (at, ch) in text.char_indices() {
        match (quote, ch) {
            (_, '\n' | '\\') => return None,
            (Some(open), _) => {
                if ch == open {
                    quote = None;
                }
            }
            (None, '"' | '\'' | '`') => quote = Some(ch),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether the text ends in `UseMethod("` or `standardGeneric("`.
fn names_generic(before: &str) -> bool {
    let Some(call) = before.strip_suffix(['"', '\'']) else {
        return false;
    };
    let call = call.trim_end().strip_suffix('(').unwrap_or_default();
    call.ends_with("UseMethod") || call.ends_with("standardGeneric")
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_end_behind_their_arguments() {
        for (text, rest) in [
            ("(x) <- 5", Some(" <- 5")),
            ("(x[1], \")\") <- 5", Some(" <- 5")),
            ("(x", None),
            (" (x)", None),
            ("(\"a", None),
        ] {
            assert_eq!(closing(text).map(|end| &text[end..]), rest, "{text}");
        }
    }
}
