//! Classes that a call makes: `Pair = Struct.new(:left, :right)`, `Row = Data.define(:page) do`,
//! `Shop = Class.new(Base)`, and the ones without a name that a test makes.

use super::{FastMap, LONGEST_CALL, Scopes, Words, facts};
use crate::domain::facts::{Facts, FieldName, Fields, Ref, RefKind, SymKind};

/// The fields of a class and the symbol of the class.
pub(super) type MadeFields<'t> = Vec<(u32, Vec<&'t str>)>;

impl<'t> Words<'t> {
    /// `Struct.new`, `Data.define`, `Class.new` or `Module.new` at `at`, and the token behind.
    fn makes_class(&self, at: usize) -> Option<(&'t str, usize)> {
        let made = match (self.at(at), self.at(at + 2)) {
            ("Struct" | "Class" | "Module", "new") | ("Data", "define") => self.at(at),
            _ => return None,
        };
        (self.at(at + 1) == ".").then_some((made, at + 3))
    }

    /// Whether the call at `start` makes the class that a constant names.
    pub(super) fn names_class(&self, start: usize) -> bool {
        start > 1
            && self.at(start - 1) == "="
            && self
                .at(start - 2)
                .starts_with(|ch: char| ch.is_ascii_uppercase())
            && self.makes_class(start).is_some()
    }

    /// `:left, "right"` behind `Struct.new`.
    fn field_names(&self, open: usize) -> Vec<&'t str> {
        let mut names = Vec::new();
        let (mut at, close) = match self.at(open) {
            "(" => match self.behind(open) {
                Some(behind) => (open + 1, behind - 1),
                None => return names,
            },
            _ => (open, self.ends.arguments[open] as usize),
        };
        let close = close.min(open + LONGEST_CALL).min(self.tokens.len());
        while at < close {
            if self.at(at) == ":" && self.is_word(at + 1) {
                names.push(self.at(at + 1));
                at += 2;
            } else if matches!(self.at(at), "," | "\n") {
                at += 1;
            } else {
                // `keyword_init: true`, a list made elsewhere.
                break;
            }
        }
        names
    }

    /// Turns such constants into classes with their methods, and names their fields.
    pub(super) fn made_classes(&self, scopes: &Scopes<'_>, facts: &mut Facts) -> MadeFields<'t> {
        let mut found = MadeFields::default();
        for at in 1..self.tokens.len() {
            let Some((made, open)) = self.makes_class(at) else {
                continue;
            };
            let named = self.names_class(at);
            // `class State < Data.define(:env)`
            if !named && self.at(at - 1) != "<" {
                continue;
            }
            let start = if named { at - 2 } else { at };
            let Some(class) = scopes.at(self.tokens[start].start as usize) else {
                continue;
            };
            let symbol = &mut facts.symbols[class as usize];
            if named {
                if symbol.kind() != SymKind::Const || symbol.name.as_str() != self.at(at - 2) {
                    continue;
                }
                symbol.kind = Some(match made {
                    "Module" => SymKind::Trait,
                    _ => SymKind::Class,
                });
                let name = symbol.name;
                for method in &mut facts.symbols {
                    if method.parent == Some(class) && method.owner.is_empty() {
                        method.owner = name;
                    }
                }
            } else if !symbol.kind().is_type() {
                continue;
            }
            if made == "Class" {
                let first = open + usize::from(self.at(open) == "(");
                if named
                    && first > open
                    && let Some((path, _)) = self.path(first)
                    && super::is_constant(&path)
                {
                    let (space, name) = match path.rsplit_once("::") {
                        Some((space, name)) => (Some(space), name),
                        None => (None, path.as_str()),
                    };
                    facts.refs.push(Ref {
                        kind: RefKind::Inherit,
                        name: name.into(),
                        qualifier: space.map(Into::into),
                        scope: Some(class),
                        line: self.tokens[first].line,
                        byte: self.tokens[first].start,
                        arity: facts::NO_ARITY,
                    });
                }
                continue;
            }
            let names = self.field_names(open);
            if made == "Module" || names.is_empty() {
                continue;
            }
            // What a new object gets is what its fields hold.
            let types = names
                .iter()
                .map(|name| format!("{}{class}:{name}", facts::HANDED_PREFIX));
            facts.fields.push(Fields {
                owner: class,
                names: names
                    .iter()
                    .map(|name| FieldName::Text((*name).to_owned()))
                    .collect(),
                types: types.collect(),
            });
            found.push((class, names));
        }
        found
    }

    /// The first method of each block that stands in no class: it stands for the class that
    /// `Class.new do .. end` makes.
    pub(super) fn first_methods(&self, scopes: &Scopes<'_>, facts: &Facts) -> FastMap<u32, u32> {
        let mut found = FastMap::default();
        for at in 0..self.tokens.len() {
            if self.at(at) == "def"
                && self.is_keyword(at)
                && let Some(block) = self.inside[at]
                && let Some(method) = scopes.at(self.tokens[at].start as usize)
                && facts.symbols[method as usize].parent.is_none()
                && facts.symbols[method as usize].kind().is_callable()
            {
                found.entry(block).or_insert(method);
            }
        }
        found
    }
}
