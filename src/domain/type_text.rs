//! Types of Java and C# as they are written: `Map<String, List<Row>>`.

/// The head of a type and its arguments: `Map` with `String` and `Row`. Arrays keep their brackets
/// in the head: `Row[]`.
pub fn parts(written: &str) -> (&str, Vec<&str>) {
    let written = written.trim();
    let Some(open) = written.find('<') else {
        return (written, Vec::new());
    };
    let Some(close) = closing(written, open) else {
        return (written, Vec::new());
    };
    if close + 1 < written.len() {
        // `List<Row>[]`, `Row<A>.Cell`
        return (written, Vec::new());
    }
    (written[..open].trim_end(), list(&written[open + 1..close]))
}

/// The head of [`parts`] alone.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub fn head(written: &str) -> &str {
    let written = written.trim();
    let open = written.find('<');
    let whole =
        open.filter(|&open| closing(written, open).is_some_and(|at| at + 1 == written.len()));
    whole.map_or(written, |open| written[..open].trim_end())
}

/// The parts of `String, Map<A, B>` between commas outside of brackets.
pub fn list(text: &str) -> Vec<&str> {
    let (mut depth, mut start, mut found) = (0_usize, 0, Vec::new());
    for (at, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' if text[..at].ends_with(['=', '-']) => {}
            '>' | ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                found.push(text[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    let last = text[start..].trim();
    if !last.is_empty() {
        found.push(last);
    }
    found
}

/// The place of the `>` for the `<` at `open`.
pub fn closing(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (at, ch) in text[open..].char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The type at the end of a text: `Map<K, V>` of `public static <K, V> Map<K, V>`; nothing where the
/// text ends otherwise.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub fn last(text: &str) -> Option<&str> {
    let text = text.trim_end();
    let bytes = text.as_bytes();
    let mut at = bytes.len();
    loop {
        match bytes.get(at.checked_sub(1)?)? {
            b'?' => at -= 1,
            b']' if at > 1 && bytes[at - 2] == b'[' => at -= 2,
            _ => break,
        }
    }
    if bytes[at - 1] == b'>' {
        let mut depth = 0_usize;
        loop {
            at = at.checked_sub(1)?;
            match bytes[at] {
                b'>' if at > 0 && matches!(bytes[at - 1], b'=' | b'-') => return None,
                b'>' => depth += 1,
                b'<' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                b';' | b'{' | b'}' | b'"' | b'+' | b'*' | b'&' if bytes[at] != b'&' => return None,
                _ => {}
            }
        }
    }
    // `(Row row, int count)`
    if at > 0 && bytes[at - 1] == b')' {
        let mut depth = 0_usize;
        let open = text[..at]
            .bytes()
            .enumerate()
            .rev()
            .find_map(|(at, byte)| {
                match byte {
                    b')' => depth += 1,
                    b'(' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(at)
            })?;
        let alone = open == 0 || bytes[open - 1].is_ascii_whitespace();
        return (alone && text[open..at].contains(',')).then(|| &text[open..]);
    }
    let word =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.') || byte >= 0x80;
    let end = at;
    while at > 0 && word(bytes[at - 1]) {
        at -= 1;
    }
    let name = &text[at..end];
    let known = name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_');
    (known
        && !matches!(
            name,
            "return" | "new" | "else" | "case" | "in" | "throw" | "await"
        ))
    .then(|| text[at..].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_split_into_head_and_arguments() {
        for (written, expected) in [
            (
                "Map<String, List<Row>>",
                ("Map", vec!["String", "List<Row>"]),
            ),
            ("Row", ("Row", vec![])),
            ("List<Row>[]", ("List<Row>[]", vec![])),
            ("Func<A, (B, C)>", ("Func", vec!["A", "(B, C)"])),
            ("Map<String", ("Map<String", vec![])),
        ] {
            assert_eq!(parts(written), expected, "{written}");
        }
    }

    #[test]
    fn the_type_in_front_of_a_name_is_found() {
        for (text, expected) in [
            ("public static <K, V> Map<K, V> ", Some("Map<K, V>")),
            (
                "  final java.util.List<Row>[]",
                Some("java.util.List<Row>[]"),
            ),
            ("private Row?", Some("Row?")),
            ("static (Row row, List<int>)", Some("(Row row, List<int>)")),
            ("f(a, b)", None),
            ("if (a)", None),
            ("a < b >", None),
            ("return", None),
            ("f(x -> y>", None),
            ("", None),
            ("é<ü>", Some("é<ü>")),
        ] {
            assert_eq!(last(text), expected, "{text}");
        }
        for text in ["public é<Map<ü, List<Ö>>[] ", ">>>", "<<<", "a>[]?"] {
            for (cut, _) in text.char_indices() {
                let _ = (last(&text[..cut]), last(&text[cut..]), parts(&text[cut..]));
            }
        }
    }
}
