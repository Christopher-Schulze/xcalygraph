//! The public types of the Java platform (`jdk_types.tsv`, written by
//! `scripts/build/generate-jdk-types.sh`): what stands above them, what their members give and how
//! many parameters a lambda for them has. The project cannot show any of it.

use super::Index;
use std::collections::HashMap;
use std::sync::OnceLock;

/// A type of the platform.
pub(super) struct JavaType {
    pub(super) name: &'static str,
    package: &'static str,
    /// The number of parameters of its one abstract method.
    pub(super) functional: Option<usize>,
    /// All types above it, `Object` included.
    pub(super) above: Vec<&'static str>,
    /// `size()int`, `MAX_VALUEint`, sorted; `get()?` where a type parameter is given.
    members: Vec<&'static str>,
}

fn types() -> &'static HashMap<&'static str, Vec<JavaType>> {
    static TYPES: OnceLock<HashMap<&'static str, Vec<JavaType>>> = OnceLock::new();
    TYPES.get_or_init(|| {
        let mut types: HashMap<&'static str, Vec<JavaType>> = HashMap::new();
        for line in include_str!("jdk_types.tsv").lines() {
            let mut parts = line.split('\t');
            let mut next = || parts.next().unwrap_or_default();
            let (name, package, marks, above, members) = (next(), next(), next(), next(), next());
            let listed = |text: &'static str| text.split(',').filter(|it| !it.is_empty());
            types.entry(name).or_default().push(JavaType {
                name,
                package,
                functional: marks.trim_start_matches('f').parse().ok(),
                above: listed(above).chain(["Object"]).collect(),
                members: listed(members).collect(),
            });
        }
        types
    })
}

impl JavaType {
    /// What a member of the type itself gives, `?` for something of a type parameter.
    fn own(&self, step: &str) -> Option<&'static str> {
        let name = step.strip_suffix("()").unwrap_or(step);
        let called = step.len() > name.len();
        let first = self.members.partition_point(|member| *member < name);
        self.members[first..]
            .iter()
            .take_while(|member| member.starts_with(name))
            .find_map(|member| {
                let rest = &member[name.len()..];
                match rest.strip_prefix("()") {
                    Some(gives) => called.then_some(gives),
                    // `MAX_VALUE` is no start of `MAX_VALUESint`.
                    None => (!called && is_field_type(rest)).then_some(rest),
                }
            })
    }
}

/// Whether the rest of `MAX_VALUEint` behind a name is a type alone.
fn is_field_type(rest: &str) -> bool {
    let plain = rest.trim_end_matches("[]");
    super::overloads::is_primitive(plain) || types().contains_key(plain)
}

impl Index<'_> {
    /// The type of the platform that a name means in a file of Java: by its import, else of
    /// `java.lang`, else the only one with the name.
    pub(super) fn java_type(&self, file: u32, name: &str) -> Option<&'static JavaType> {
        let (package, name) = match name.rsplit_once('.') {
            Some((package, name)) => (Some(package), name),
            None => (None, name),
        };
        let known = types().get(name)?;
        let of = |package: &str| {
            let mut found = known.iter().filter(|it| it.package == package);
            found.next().filter(|_| found.next().is_none())
        };
        if let Some(package) = package.filter(|it| it.starts_with(char::is_lowercase)) {
            return of(package);
        }
        let imports = &self.facts(file)?.imports;
        let stated = imports
            .iter()
            .find(|import| import.names.iter().any(|it| it.as_str() == name));
        if let Some(stated) = stated {
            return of(&stated.spec);
        }
        let stars = imports
            .iter()
            .filter(|import| import.names.iter().any(|it| it == "*"))
            .filter_map(|import| of(&import.spec));
        stars
            .chain(of("java.lang"))
            .next()
            .or_else(|| known.first().filter(|_| known.len() == 1))
    }

    /// What `size()` or `MAX_VALUE` of a type of the platform gives.
    pub(super) fn java_result(&self, file: u32, class: &str, step: &str) -> Option<&'static str> {
        let class = self.java_type(file, class)?;
        let gives = class.own(step).or_else(|| {
            let mut above = class.above.iter();
            above.find_map(|name| {
                let known = types().get(name)?;
                known.iter().find_map(|it| it.own(step))
            })
        })?;
        (gives != "?").then_some(gives)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_are_found_by_their_whole_name() {
        let of = |name: &str, step: &str| types()[name][0].own(step);
        assert_eq!(of("Long", "MAX_VALUE"), Some("long"));
        assert_eq!(of("Long", "MAX"), None);
        assert_eq!(of("String", "toCharArray()"), Some("char[]"));
        assert_eq!(of("String", "toCharArray"), None);
        assert_eq!(of("Map", "get()"), Some("?"));
        assert_eq!(types()["BiFunction"][0].functional, Some(2));
        assert_eq!(types()["ArrayList"][0].functional, None);
        assert!(
            types()["ByteArrayInputStream"][0]
                .above
                .contains(&"InputStream")
        );
        assert_eq!(types()["Modifier"].len(), 3);
    }
}
