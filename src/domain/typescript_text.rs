//! Readings of stored TypeScript declaration text.

/// Utility types whose members are those of their first argument.
const TRANSPARENT: [&str; 6] = [
    "Readonly",
    "Partial",
    "Required",
    "NonNullable",
    "Omit",
    "Pick",
];

/// Names of the types an alias declaration stands for: `type A = B`, `B<T>`, `ns.B`,
/// `Omit<B, "x">` and every named part of `B & C`. Unions and computed types name none.
pub fn alias_targets(signature: &str) -> Vec<&str> {
    let Some(equals) = top_level(signature, b'=').next() else {
        return Vec::new();
    };
    let text = signature[equals + 1..].trim().trim_end_matches(';');
    if top_level(text, b'|').next().is_some() || top_level(text, b'?').next().is_some() {
        return Vec::new();
    }
    let mut start = 0;
    let mut targets = Vec::new();
    for end in top_level(text, b'&').chain(std::iter::once(text.len())) {
        targets.extend(named(text[start..end].trim()));
        start = (end + 1).min(text.len());
    }
    targets
}

fn named(text: &str) -> Option<&str> {
    let (name, arguments) = match text.split_once('<') {
        Some((name, rest)) => (name.trim_end(), Some(rest.strip_suffix('>')?)),
        None => (text, None),
    };
    let word = |part: &str| {
        !part.is_empty()
            && !part.starts_with(|ch: char| ch.is_ascii_digit())
            && part
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
    };
    if !name.split('.').all(word) {
        return None;
    }
    match arguments {
        Some(arguments) if TRANSPARENT.contains(&name) => {
            let first = top_level(arguments, b',').next().unwrap_or(arguments.len());
            named(arguments[..first].trim())
        }
        _ => Some(name),
    }
}

/// Source text of the function a variable takes its value from. The grammars count the `await` of
/// `await api.get<User>()` and `await (x).load()` as part of the function.
pub fn called(function: &str) -> String {
    let text = crate::domain::facts::normalize_space(function);
    match text.strip_prefix("await ") {
        Some(callee) => callee.to_owned(),
        None => text,
    }
}

/// Declared type of the member `key` in the object type `{ key: Type; .. }`.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub fn member_type<'a>(object: &'a str, key: &str) -> Option<&'a str> {
    let body = object.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut ends: Vec<usize> = (*b";,\n")
        .into_iter()
        .flat_map(|separator| top_level(body, separator))
        .collect();
    ends.sort_unstable();
    let mut start = 0;
    for end in ends.into_iter().chain(std::iter::once(body.len())) {
        let member = body[start..end].trim();
        start = (end + 1).min(body.len());
        let member = member.strip_prefix("readonly ").unwrap_or(member);
        let Some(rest) = member.strip_prefix(key) else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(declared) = rest.strip_prefix('?').unwrap_or(rest).strip_prefix(':') {
            return Some(declared.trim());
        }
    }
    None
}

/// Positions of `wanted` outside brackets and string literals; `=>` is no `=`.
fn top_level(text: &str, wanted: u8) -> impl Iterator<Item = usize> + '_ {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut quote = None;
    (0..bytes.len()).filter(move |&index| {
        let byte = bytes[index];
        if let Some(open) = quote {
            if byte == open {
                quote = None;
            }
            return false;
        }
        let arrow = byte == b'>' && index > 0 && bytes[index - 1] == b'=';
        match byte {
            b'"' | b'\'' | b'`' => quote = Some(byte),
            b'<' | b'(' | b'[' | b'{' => depth += 1,
            b'>' if arrow => {}
            b'>' | b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && byte == wanted && bytes.get(index + 1) != Some(&b'>')
    })
}

/// Type parameters of `interface Route<T, E extends Env = Env>`: `T` and `E`, none without a
/// list. `None` for a clipped list.
pub fn type_parameters(signature: &str) -> Option<Vec<&str>> {
    match signature.split_once('<') {
        Some((head, list)) if !head.contains(" extends ") => {
            type_parameter_names(list).map(|(names, _)| names)
        }
        _ => Some(Vec::new()),
    }
}

/// Names of the type parameters behind an opened `<` and the length of the list.
pub fn type_parameter_names(list: &str) -> Option<(Vec<&str>, usize)> {
    let mut names = Vec::new();
    let mut depth = 0usize;
    let mut quote = None;
    let mut start = 0;
    let mut previous = ' ';
    for (index, ch) in list.char_indices() {
        let ends = depth == 0 && (ch == ',' || ch == '>' && previous != '=');
        match (quote, ch) {
            (Some(open), _) => {
                if ch == open && previous != '\\' {
                    quote = None;
                }
            }
            (None, '"' | '\'' | '`') => quote = Some(ch),
            (None, _) if ends => {
                let name = list[start..index]
                    .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')))
                    .find(|word| !matches!(*word, "" | "const" | "in" | "out"));
                names.extend(name);
                if ch == '>' {
                    return Some((names, index));
                }
                start = index + 1;
            }
            (None, '<' | '(' | '[' | '{') => depth += 1,
            (None, '>') if previous == '=' => {}
            (None, '>' | ')' | ']' | '}') => depth = depth.checked_sub(1)?,
            _ => {}
        }
        previous = ch;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::alias_targets;

    #[test]
    fn aliases_name_the_types_they_stand_for() {
        for (signature, expected) in [
            ("type A = B", vec!["B"]),
            ("type A<T = Default> = ns.B<T>;", vec!["ns.B"]),
            ("type A = Omit<Readonly<B>, 'x' | 'y'>", vec!["B"]),
            ("type A = B & C<D | E> & { x: 1 }", vec!["B", "C"]),
            ("type A = B | C", vec![]),
            ("type A = (x: B) => C", vec![]),
            ("type A = B[]", vec![]),
            ("type A = T extends B ? C : D", vec![]),
            ("type A = typeof b", vec![]),
            ("type A = B['x']", vec![]),
            ("type A", vec![]),
        ] {
            assert_eq!(alias_targets(signature), expected, "{signature}");
        }
    }
}
