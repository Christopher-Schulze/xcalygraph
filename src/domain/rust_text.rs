//! Rust source text that the extraction records and the resolver reads again.

/// Longest callback kept with the step that calls it.
const CALLBACK_BUDGET: usize = 80;

/// Standard methods whose result has the type their callback gives back.
pub fn takes_callback(method: &str) -> bool {
    matches!(
        method,
        "map"
            | "and_then"
            | "filter_map"
            | "flat_map"
            | "map_while"
            | "find_map"
            | "map_or"
            | "map_or_else"
    )
}

/// The method that the operator `a + b`, `a |= b` or `a[b]` calls on `a`. `None` for comparisons,
/// which the prelude types derive, and for operators no type can define.
#[cfg(feature = "lang-rust")]
pub fn operator_method(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "+" => "add",
        "-" => "sub",
        "*" => "mul",
        "/" => "div",
        "%" => "rem",
        "&" => "bitand",
        "|" => "bitor",
        "^" => "bitxor",
        "<<" => "shl",
        ">>" => "shr",
        "+=" => "add_assign",
        "-=" => "sub_assign",
        "*=" => "mul_assign",
        "/=" => "div_assign",
        "%=" => "rem_assign",
        "&=" => "bitand_assign",
        "|=" => "bitor_assign",
        "^=" => "bitxor_assign",
        "<<=" => "shl_assign",
        ">>=" => "shr_assign",
        "[" => "index",
        _ => return None,
    })
}

/// The method that `-a`, `!a` or `*a` calls on `a`.
#[cfg(feature = "lang-rust")]
pub fn prefix_method(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "-" => "neg",
        "!" => "not",
        "*" => "deref",
        _ => return None,
    })
}

/// The callback among the call `arguments`, which is the last of them: `Object::as_dict` as
/// written, `|o| o.get(b"Key").ok()` as `|o|o.get().ok()`. `None` for a body that is more than
/// one chain of members. The short form gives itself.
pub fn callback_shape(arguments: &str) -> Option<String> {
    let text = last_argument(arguments)?;
    let text = text
        .strip_prefix("move")
        .filter(|rest| rest.trim_start().starts_with('|'))
        .map_or(text, str::trim_start);
    let mut shape = String::new();
    let body = match text.strip_prefix('|') {
        Some(closure) => {
            let (parameter, body) = closure.split_once('|')?;
            let parameter = parameter.trim().trim_start_matches('&').trim_start();
            let parameter = parameter.strip_prefix("mut ").unwrap_or(parameter).trim();
            if parameter.is_empty() || !parameter.bytes().all(is_word) {
                return None;
            }
            shape.push('|');
            shape.push_str(parameter);
            shape.push('|');
            let body = body.trim_start().trim_start_matches(['&', '*']);
            body.strip_prefix("mut ").unwrap_or(body)
        }
        None if text.bytes().all(|byte| is_word(byte) || byte == b':') => text,
        None => return None,
    };
    push_chain(&mut shape, body)?;
    let complete = !shape.is_empty() && !shape.ends_with('|');
    (complete && shape.len() <= CALLBACK_BUDGET).then_some(shape)
}

/// The type the call `method::<Vec<Item>>(arguments)` names for its result, as `::<Vec<Item>>`
/// without spaces. `None` for several types, for one that says nothing and for a lookup by key:
/// `map.get::<str>(key)` names the type of the key, `extensions.get::<Limits>()` that of the value.
pub fn named_result(method: &str, turbofish: &str, arguments: &str) -> Option<String> {
    let names = match method {
        "collect" | "sum" | "product" | "parse" | "downcast" | "insert" => true,
        "get" | "get_mut" | "remove" | "downcast_ref" | "downcast_mut" => {
            arguments.trim().is_empty()
        }
        _ => false,
    };
    if !names {
        return None;
    }
    let shape: String = turbofish.split_whitespace().collect();
    let named = shape.strip_prefix("::<")?.strip_suffix('>')?;
    let plain = named
        .bytes()
        .all(|byte| is_word(byte) || matches!(byte, b':' | b'<' | b'>' | b'&'));
    (plain && !named.is_empty() && named != "_" && shape.len() <= CALLBACK_BUDGET).then_some(shape)
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// The text behind the last comma outside brackets and literals.
fn last_argument(arguments: &str) -> Option<&str> {
    let arguments = arguments.trim();
    let arguments = arguments.strip_suffix(',').unwrap_or(arguments);
    let bytes = arguments.as_bytes();
    let mut start = 0;
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b',' {
            start = at + 1;
        }
        at = unit_end(bytes, at)?;
    }
    Some(arguments[start..].trim())
}

/// End of the literal, bracket group or single byte that starts at `at`.
fn unit_end(bytes: &[u8], at: usize) -> Option<usize> {
    match bytes[at] {
        b'"' => literal_end(bytes, at),
        b'\'' => match bytes.get(at + 1)? {
            b'\\' => literal_end(bytes, at),
            _ if bytes.get(at + 2) == Some(&b'\'') => Some(at + 3),
            _ => Some(at + 1),
        },
        b'(' | b'[' | b'{' => {
            let mut depth = 1usize;
            let mut at = at + 1;
            while depth > 0 {
                match bytes.get(at)? {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth -= 1,
                    b'"' | b'\'' => {
                        at = unit_end(bytes, at)?;
                        continue;
                    }
                    _ => {}
                }
                at += 1;
            }
            Some(at)
        }
        _ => Some(at + 1),
    }
}

/// Position behind the closing quote of the literal at `at`.
fn literal_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut end = at + 1;
    while bytes.get(end)? != &bytes[at] {
        end += if bytes[end] == b'\\' { 2 } else { 1 };
    }
    Some(end + 1)
}

/// Adds a chain of members without its call arguments and line breaks.
fn push_chain(shape: &mut String, chain: &str) -> Option<()> {
    let bytes = chain.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let end = unit_end(bytes, at)?;
        match bytes[at] {
            b'(' => shape.push_str("()"),
            b'.' | b'?' | b':' => shape.push(char::from(bytes[at])),
            byte if byte.is_ascii_whitespace() => {
                let next = bytes[at..].iter().find(|byte| !byte.is_ascii_whitespace());
                if !matches!(next, None | Some(b'.' | b'?')) && !shape.ends_with('.') {
                    return None;
                }
            }
            byte if is_word(byte) => {
                let word = bytes[at..]
                    .iter()
                    .take_while(|&&byte| is_word(byte))
                    .count();
                shape.push_str(&chain[at..at + word]);
                at += word;
                continue;
            }
            _ => return None,
        }
        at = end;
    }
    Some(())
}

/// `Row<T>` of `type Item<T> = Row<T>;`; none for `type Sampler: Sample<X = Self>;`.
pub fn aliased(signature: &str) -> Option<&str> {
    let (mut depth, mut before) = (0_i32, 0);
    for (at, byte) in signature.bytes().enumerate() {
        match byte {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' if before != b'-' => depth -= 1,
            b')' | b']' => depth -= 1,
            b'=' if depth == 0 => {
                return Some(signature[at + 1..].trim().trim_end_matches(';').trim_end());
            }
            _ => {}
        }
        before = byte;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_result_is_one_type() {
        let cases = [
            ("collect", "::<Vec< Item >>", "", Some("::<Vec<Item>>")),
            ("get", "::<a::Item>", " ", Some("::<a::Item>")),
            ("get", "::<Item>", "key", None),
            ("convert", "::<Item>", "", None),
            ("parse", "::<_>", "", None),
            ("parse", "::<A, B>", "", None),
            ("parse", "::<(A)>", "", None),
            ("parse", "::<'a>", "", None),
            ("parse", "", "", None),
        ];
        for (method, turbofish, arguments, expected) in cases {
            let found = named_result(method, turbofish, arguments);
            assert_eq!(
                found.as_deref(),
                expected,
                "{method}{turbofish}({arguments})"
            );
        }
    }

    #[test]
    fn callbacks_keep_their_path_or_one_member_chain() {
        let cases = [
            ("Object::as_dict", Some("Object::as_dict")),
            ("\n    Object::as_dict,\n", Some("Object::as_dict")),
            ("0, Entry::size", Some("Entry::size")),
            ("|o| o.as_dict().ok()", Some("|o|o.as_dict().ok()")),
            ("|o|o.as_dict().ok()", Some("|o|o.as_dict().ok()")),
            (
                "move |&o| &o\n    .get(b\"a,)\", ')')?\n    .name",
                Some("|o|o.get()?.name"),
            ),
            ("|o| self.load(*o)", Some("|o|self.load()")),
            ("|o| Entry::new(o, 1)", Some("|o|Entry::new()")),
            ("|o| o.size() + 1", None),
            ("|o| o.size() as usize", None),
            ("|o| { o.size() }", None),
            ("|(a, b)| a.size()", None),
            ("|o: &Entry| o.size()", None),
            ("|o| o.items[0]", None),
            ("|o| o.name(\"open", None),
            ("|o", None),
            ("|o|", None),
            ("", None),
            ("make()", None),
        ];
        for (arguments, expected) in cases {
            assert_eq!(
                callback_shape(arguments).as_deref(),
                expected,
                "{arguments}"
            );
        }
    }
}
