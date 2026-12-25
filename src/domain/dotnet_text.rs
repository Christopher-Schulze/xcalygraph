//! What names mean in .NET code by custom.

/// `Row` of `IReadOnlyList<Row>` and `Row[]`: what `foreach` gives. The two arguments of a
/// dictionary are no element.
pub fn element(written: &str) -> Option<&str> {
    let written = written.trim().trim_end_matches('?').trim_end();
    if let Some(item) = written.strip_suffix("[]") {
        return is_name(item).then_some(item);
    }
    let (container, rest) = written.split_once('<')?;
    let container = container.rsplit('.').next()?;
    let item = rest.strip_suffix('>')?.trim().trim_end_matches('?');
    let holds = [
        "List",
        "Enumerable",
        "Collection",
        "Set",
        "Array",
        "Queue",
        "Stack",
        "Queryable",
    ]
    .iter()
    .any(|kind| container.ends_with(kind));
    (holds && is_name(item)).then_some(item)
}

fn is_name(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
        && text
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
}

/// Functions whose only type argument is the type of their result by the custom of .NET:
/// `provider.GetRequiredService<IStore>()`.
pub fn gives_its_type(name: &str) -> bool {
    ["Get", "Resolve", "Require", "Create"]
        .iter()
        .any(|verb| name.starts_with(verb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containers_have_an_element() {
        for (written, expected) in [
            ("IReadOnlyList<Row>", Some("Row")),
            ("System.Collections.Generic.List<a.Row?>?", Some("a.Row")),
            ("Row[]", Some("Row")),
            ("Row[]?", Some("Row")),
            ("List<List<Row>>", None),
            ("Dictionary<string, Row>", None),
            ("Task<Row>", None),
            ("Row", None),
            ("<Row>", None),
        ] {
            assert_eq!(element(written), expected, "{written}");
        }
    }
}
