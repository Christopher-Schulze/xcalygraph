//! Parameters in the signature of a C function: `int each(visit_fn fn, int (*other)(int))`.

pub struct Parameter {
    pub position: u32,
    /// Its type may be a pointer to a function: `int (*other)(int)` or the name of a type, but
    /// neither a number nor a pointer to data.
    pub may_point: bool,
}

const VALUES: [&str; 14] = [
    "int", "char", "long", "short", "unsigned", "signed", "float", "double", "bool", "_Bool",
    "size_t", "ssize_t", "enum", "struct",
];

/// The parameter `name` of a signature.
pub fn position(signature: &str, name: &str) -> Option<Parameter> {
    let list = &signature[signature.find('(')? + 1..];
    let mut depth = 0_usize;
    let mut start = 0;
    let mut position = 0;
    for (at, ch) in list.char_indices() {
        if depth == 0 && matches!(ch, ',' | ')') {
            if let Some(may_point) = declares(&list[start..at], name) {
                return Some(Parameter {
                    position,
                    may_point,
                });
            }
            if ch == ')' {
                return None;
            }
            position += 1;
            start = at + 1;
        }
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

/// Whether one parameter may point to a function; `None` unless it declares `name`.
fn declares(parameter: &str, name: &str) -> Option<bool> {
    let words = |text| -> Vec<&str> {
        str::split(text, |ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .filter(|word| !word.is_empty())
            .collect()
    };
    if let Some(open) = parameter.find("(*") {
        let inner = parameter[open..].split(')').next().unwrap_or_default();
        return (words(inner).last() == Some(&name)).then_some(true);
    }
    let words = words(parameter.split('[').next().unwrap_or_default());
    if words.last() != Some(&name) {
        return None;
    }
    let value = words.iter().any(|word| VALUES.contains(word));
    Some(!value && !parameter.contains(['*', '[']))
}
