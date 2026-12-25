//! What the metadata and the markup of a Salesforce project name: classes, objects, fields and the
//! method that a flow runs. The file of a field also states its type and the object it looks up.

use crate::domain::facts::{
    Facts, NO_ARITY, Ref, RefKind, SALESFORCE_NAME, SourceIdentity, SourceIdentityKind,
};

struct Reader<'t, 'f> {
    text: &'t str,
    facts: &'f mut Facts,
    /// A place and its line: names come mostly in order.
    counted: (usize, u32),
}

pub(super) fn extract(path: &str, text: &str, facts: &mut Facts) {
    let name = path.rsplit('/').next().unwrap_or(path);
    let kind = name
        .strip_suffix("-meta.xml")
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, kind)| kind);
    let mut reader = Reader {
        text,
        facts,
        counted: (0, 1),
    };
    match kind {
        Some("field") => {
            for (_, object) in elements(text, "referenceTo") {
                reader.name("object", object);
            }
            let one = |tag: &str| elements(text, tag).next().map_or("", |(_, text)| text);
            let identity = format!(
                "F\t{}\t{}\t{}",
                one("type"),
                one("referenceTo"),
                one("relationshipName")
            );
            reader.facts.source_identities = Some(Box::new([SourceIdentity {
                kind: SourceIdentityKind::ApexDeclarations,
                index: 0,
                identity: identity.to_ascii_lowercase(),
            }]));
        }
        Some("md") => {
            // `Handler.Shelf.md-meta.xml` is a record of `Handler__mdt`.
            if let Some((object, _)) = name.split_once('.') {
                reader.add("record", object, 0);
            }
            for (_, value) in elements(text, "value") {
                if value.starts_with(|ch: char| ch.is_ascii_alphabetic())
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
                {
                    reader.name("value", value);
                }
            }
        }
        Some("permissionset" | "profile") => {
            for (_, class) in elements(text, "apexClass") {
                reader.name("class", class);
            }
        }
        Some("testSuite") => {
            for (_, class) in elements(text, "testClassName") {
                reader.name("class", class);
            }
        }
        Some("flow") => {
            for (_, call) in elements(text, "actionCalls") {
                if elements(call, "actionType").any(|(_, kind)| kind == "apex") {
                    for (_, class) in elements(call, "actionName") {
                        reader.name("invocable", class);
                    }
                }
            }
            for (_, object) in elements(text, "object") {
                reader.name("object", object);
            }
        }
        Some(_) => {}
        None if !name.ends_with(".xml") => reader.markup(),
        None => {}
    }
}

/// The texts of the elements of a name, with the place of each.
fn elements<'t>(text: &'t str, tag: &str) -> impl Iterator<Item = (usize, &'t str)> {
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            let found = at + text.get(at..)?.find(&open)?;
            let head = found + open.len();
            let end = head + text[head..].find('>')?;
            at = end + 1;
            // `<value>` and `<value xsi:type="xsd:string">`, not `<values>` or `<value/>`.
            let named = matches!(text.as_bytes()[head], b'>' | b' ' | b'\t' | b'\n' | b'\r');
            if !named || text[..end].ends_with('/') {
                continue;
            }
            let stop = at + text[at..].find(&close)?;
            let start = at;
            at = stop + close.len();
            return Some((start, text[start..stop].trim()));
        }
    })
}

impl<'t> Reader<'t, '_> {
    /// A name that is a part of the text.
    fn name(&mut self, form: &str, name: &'t str) {
        let byte = name.as_ptr() as usize - self.text.as_ptr() as usize;
        self.add(form, name, byte);
    }

    fn add(&mut self, form: &str, name: &str, byte: usize) {
        if name.is_empty() {
            return;
        }
        let (from, line) = if self.counted.0 <= byte {
            self.counted
        } else {
            (0, 1)
        };
        let text = &self.text.as_bytes()[from..byte];
        let line = line + memchr::memchr_iter(b'\n', text).count() as u32;
        self.counted = (byte, line);
        self.facts.refs.push(Ref {
            kind: RefKind::Path,
            name: name.into(),
            qualifier: Some(format!("{SALESFORCE_NAME}{form}").as_str().into()),
            scope: None,
            line,
            byte: byte as u32,
            arity: NO_ARITY,
        });
    }

    /// `controller="ShelfService" extensions="One,Two"` on the first element of a component or
    /// page.
    fn markup(&mut self) {
        let text = self.text;
        let mut start = 0;
        loop {
            let Some(at) = text[start..].find('<') else {
                return;
            };
            start += at;
            let rest = &text[start..];
            if rest.starts_with("<!--") {
                let Some(end) = rest.find("-->") else {
                    return;
                };
                start += end;
            } else if rest.starts_with("<aura:") || rest.starts_with("<apex:") {
                break;
            } else {
                start += 1;
            }
        }
        let end = text[start..]
            .find('>')
            .map_or(text.len(), |end| start + end);
        for attribute in ["controller=", "extensions="] {
            // `data-controller` is another attribute.
            let Some(at) = text[start..end]
                .match_indices(attribute)
                .map(|(at, _)| start + at)
                .find(|&at| text[..at].ends_with(|ch: char| ch.is_whitespace()))
            else {
                continue;
            };
            let from = at + attribute.len();
            let Some(quote) = text[from..end]
                .chars()
                .next()
                .filter(|ch| matches!(ch, '"' | '\''))
            else {
                continue;
            };
            let Some(length) = text[from + 1..end].find(quote) else {
                continue;
            };
            for name in text[from + 1..from + 1 + length].split(',') {
                self.name("class", name.trim());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_names_classes_objects_and_types() {
        for (path, text, wanted) in [
            (
                "a/Line.permissionset-meta.xml",
                "<P><classAccesses>\n<apexClass>Shop</apexClass><enabled/></classAccesses></P>",
                vec!["class Shop 2"],
            ),
            (
                "a/Handler.One.md-meta.xml",
                "<values><field>A</field><value xsi:type=\"xsd:string\">Shop</value>\n<value>no name</value><value/></values>",
                vec!["record Handler 1", "value Shop 1"],
            ),
            (
                "a/Close.flow-meta.xml",
                "<actionCalls><actionName>Mail</actionName><actionType>email</actionType></actionCalls>\n<actionCalls><actionName>Shop</actionName><actionType>apex</actionType></actionCalls>",
                vec!["invocable Shop 2"],
            ),
            (
                "a/page.cmp",
                "<!-- <aura:component controller=\"No\"> -->\n<aura:component implements=\"a\" controller='Shop'><b controller=\"No\"/>",
                vec!["class Shop 2"],
            ),
            (
                "a/open.flow-meta.xml",
                "<actionCalls><actionName>Shop",
                vec![],
            ),
        ] {
            let mut facts = Facts::default();
            extract(path, text, &mut facts);
            let found: Vec<String> = facts
                .refs
                .iter()
                .map(|found| {
                    let form = found.qualifier.as_deref().unwrap_or_default();
                    let form = form.trim_start_matches(SALESFORCE_NAME);
                    format!("{form} {} {}", found.name, found.line)
                })
                .collect();
            assert_eq!(found, wanted, "{path}");
        }
    }
}
