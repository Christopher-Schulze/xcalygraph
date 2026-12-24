//! Ruby: constants by the modules around them, methods of a class or of its objects, arguments.

use super::{Confidence, Ids, Imports, Index, NONE, Outcome, Role, pick_members};
use crate::domain::facts::{self, Binding, Ref, RefKind, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastMap as HashMap;

/// Classes and modules by their full name, with every part that some file opens.
#[derive(Default)]
pub(super) struct RubyClasses<'a> {
    parts: HashMap<String, Ids>,
    /// The first part of the class a symbol is a part of.
    first: HashMap<u32, u32>,
    /// Methods and constants.
    members: HashMap<(u32, &'a str), Ids>,
}

impl<'a> Index<'a> {
    fn ruby_classes(&self) -> &RubyClasses<'a> {
        self.ruby.get_or_init(|| {
            let mut classes = RubyClasses::default();
            let mut members = Vec::new();
            for (id, symbol) in self.symbols.iter().enumerate() {
                if self.file_type(symbol.file) != Some(FileType::Ruby) {
                    continue;
                }
                let id = id as u32;
                if symbol.kind.is_type() {
                    let parts = classes.parts.entry(self.ruby_full_name(id)).or_default();
                    parts.push(id);
                    classes.first.insert(id, parts[0]);
                } else if symbol.parent != NONE {
                    members.push(id);
                }
            }
            for id in members {
                let symbol = &self.symbols[id as usize];
                if let Some(&class) = classes.first.get(&symbol.parent) {
                    classes
                        .members
                        .entry((class, symbol.name.as_str()))
                        .or_default()
                        .push(id);
                }
            }
            classes
        })
    }

    /// The methods or the constant `name` of a class: of any of its parts, else of the nearest class or module
    /// above it.
    pub(super) fn ruby_members(&self, class: u32, name: &str) -> Ids {
        let classes = self.ruby_classes();
        let Some(&first) = classes.first.get(&class) else {
            return Ids::new();
        };
        let mut level: Ids = smallvec::smallvec![first];
        let mut visited = level.clone();
        while !level.is_empty() {
            let found: Ids = level
                .iter()
                .filter_map(|&class| classes.members.get(&(class, name)))
                .flatten()
                .copied()
                .collect();
            if !found.is_empty() {
                return found;
            }
            let mut above = Ids::new();
            for &class in &level {
                let parts = classes.parts.get(&self.ruby_full_name(class));
                for part in parts.into_iter().flatten() {
                    for parent in self.supertypes.get(part).into_iter().flatten() {
                        if let Some(&parent) = classes.first.get(parent)
                            && !visited.contains(&parent)
                        {
                            visited.push(parent);
                            above.push(parent);
                        }
                    }
                }
            }
            level = above;
        }
        Ids::new()
    }

    /// `Rack::Utils` as Ruby finds it: from the innermost module around the reference outwards.
    /// Every part of a class that several files open counts.
    pub(super) fn ruby_constant(&self, file: u32, scope: Option<u32>, path: &str) -> Option<Ids> {
        let path = path.replace('.', "::");
        let path = path.strip_prefix("::").unwrap_or(&path);
        if !path.starts_with(|ch: char| ch.is_uppercase()) {
            return None;
        }
        let classes = self.ruby_classes();
        let mut around = scope.map_or(NONE, |scope| self.base[file as usize] + scope);
        while around != NONE && !self.symbols[around as usize].kind.is_type() {
            around = self.symbols[around as usize].parent;
        }
        let mut module = if around == NONE {
            String::new()
        } else {
            self.ruby_full_name(around)
        };
        while !module.is_empty() {
            if let Some(found) = classes.parts.get(&format!("{module}::{path}")) {
                return Some(found.clone());
            }
            module.truncate(module.rfind("::").unwrap_or(0));
        }
        classes.parts.get(path).cloned()
    }

    /// The constant `LIMIT` of the modules around the reference, innermost first, or `Row::LIMIT`.
    fn ruby_value(&self, file: u32, reference: &Ref) -> Option<Ids> {
        let constants = |class: u32| -> Ids {
            let mut found = self.ruby_members(class, &reference.name);
            found.retain(|&mut symbol| self.symbols[symbol as usize].kind == SymKind::Const);
            found
        };
        if let Some(path) = reference.qualifier.as_deref() {
            let class = *self.ruby_constant(file, reference.scope, path)?.first()?;
            return Some(constants(class)).filter(|found| !found.is_empty());
        }
        let mut around = self.base[file as usize] + reference.scope?;
        loop {
            let symbol = &self.symbols[around as usize];
            if symbol.kind.is_type() {
                let found = constants(around);
                if !found.is_empty() {
                    return Some(found);
                }
            }
            if symbol.parent == NONE {
                return None;
            }
            around = symbol.parent;
        }
    }

    /// `Rack::Auth::Basic` of `module Rack; class Auth::Basic`.
    pub(super) fn ruby_full_name(&self, symbol: u32) -> String {
        let mut name = String::new();
        let mut at = symbol;
        while at != NONE {
            let symbol = &self.symbols[at as usize];
            if symbol.kind.is_type() {
                let written = symbol
                    .signature
                    .split_whitespace()
                    .nth(1)
                    .filter(|written| written.ends_with(&*symbol.name))
                    .unwrap_or(&symbol.name);
                name = if name.is_empty() {
                    written.to_owned()
                } else {
                    format!("{written}::{name}")
                };
            }
            at = symbol.parent;
        }
        name
    }

    /// `Rack::Utils.escape(x)`: a method of the class itself, not of its objects, when both have it.
    pub(super) fn ruby_class_call(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let creates = reference.kind == RefKind::Call
            && reference
                .name
                .starts_with(|ch: char| ch.is_ascii_uppercase())
            && reference
                .qualifier
                .as_deref()
                .is_none_or(|path| path.starts_with(|ch: char| ch.is_ascii_uppercase()));
        if creates
            || matches!(
                reference.kind,
                RefKind::Type | RefKind::Implement | RefKind::Inherit
            )
        {
            let full = match reference.qualifier.as_deref() {
                Some(path) => format!("{path}::{}", reference.name),
                None => reference.name.to_string(),
            };
            let Some(found) = self.ruby_constant(file, reference.scope, &full) else {
                return self.ruby_value(file, reference).map(|constant| {
                    pick_members(self, constant, Confidence::Exact, facts::NO_ARITY)
                });
            };
            // `Rack` of a hundred files that open it is a name around the constant meant.
            let parts = if reference.kind == RefKind::Type {
                1
            } else {
                4
            };
            return (found.len() <= parts).then(|| {
                let targets = found
                    .iter()
                    .map(|&part| (part, Confidence::Exact))
                    .collect();
                Outcome::Targets(targets, Confidence::Exact)
            });
        }
        let path = reference.qualifier.as_deref()?;
        if reference.kind != RefKind::Call
            || reference.name == "new"
            || !path.starts_with(|ch: char| ch == ':' || ch.is_ascii_uppercase())
            || !path
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == ':')
        {
            return None;
        }
        let classes = self.ruby_constant(file, reference.scope, path)?;
        let mut members: Ids = classes
            .iter()
            .flat_map(|&class| self.members(class, &reference.name))
            .collect();
        let own = |symbol: u32| {
            let head = self.symbols[symbol as usize].signature.strip_prefix("def ");
            head.and_then(|head| head.split(['(', ' ']).next())
                .is_some_and(|name| name.contains('.'))
        };
        if members.iter().any(|&member| own(member)) {
            members.retain(|&mut member| own(member));
        }
        if members.is_empty() {
            return Some(Outcome::Unresolved);
        }
        Some(pick_members(
            self,
            members,
            Confidence::Exact,
            reference.arity,
        ))
    }

    /// `save(row)` and `row` as a value: a method of the class around it, else of the file.
    pub(super) fn ruby_bare_call(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        if reference.qualifier.is_some()
            || !matches!(reference.kind, RefKind::Call | RefKind::Value)
            || reference
                .name
                .starts_with(|ch: char| ch.is_ascii_uppercase())
        {
            return None;
        }
        let name = reference.name.as_str();
        let around = self.owner_type(file, reference.scope).unwrap_or_default();
        let mut found: Ids = around
            .iter()
            .flat_map(|&class| self.members(class, name))
            .collect();
        if found.is_empty() {
            let facts = self.facts(file)?;
            found = self
                .named_symbols(file, facts, name)
                .filter(|(_, symbol)| {
                    *symbol.name == *name && symbol.parent.is_none() && symbol.kind().is_callable()
                })
                .map(|(local, _)| self.base[file as usize] + local as u32)
                .collect();
        }
        if found.is_empty() {
            return None;
        }
        Some(pick_members(
            self,
            found,
            Confidence::Exact,
            reference.arity,
        ))
    }

    /// A bare call that neither the class nor the file answers: a method of the block's object
    /// (`get "/" do` of an application), never one of another test file.
    pub(super) fn ruby_guess(&self, file: u32, outcome: Outcome) -> Outcome {
        let Outcome::Targets(mut targets, _) = outcome else {
            return outcome;
        };
        targets.retain(|&mut (symbol, _)| {
            self.symbols.get(symbol as usize).is_none_or(|symbol| {
                symbol.file == file
                    || self.input.files[symbol.file as usize].role != Role::Test
                    || !symbol.kind.is_callable()
                    || symbol.parent == NONE
                        && !self.input.files[symbol.file as usize]
                            .path
                            .contains("spec_")
                        && !self.input.files[symbol.file as usize]
                            .path
                            .ends_with("_spec.rb")
                        && !self.input.files[symbol.file as usize]
                            .path
                            .ends_with("_test.rb")
            })
        });
        for target in &mut targets {
            target.1 = Confidence::Inferred;
        }
        if targets.is_empty() {
            Outcome::Unresolved
        } else {
            Outcome::Targets(targets, Confidence::Inferred)
        }
    }

    /// The parameter of the block of `request do |response|`: what the method yields.
    pub(super) fn ruby_yielded(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        call: &str,
    ) -> Option<Ids> {
        let callee = super::receiver_call(call, scope, binding.line, binding.value_byte);
        let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &callee) else {
            return None;
        };
        let &[(method, _)] = targets.as_slice() else {
            return None;
        };
        let owner = self.symbols[method as usize].file;
        let inside = method - self.base[owner as usize];
        let handed = self
            .facts(owner)?
            .bindings
            .iter()
            .find(|known| known.scope == Some(inside) && known.name == "yield")?;
        self.ruby_result(owner, Some(inside), &handed.type_name)
            .map(|(types, _)| types)
    }

    /// The methods that take this many arguments; all when none does.
    pub(super) fn ruby_taking(&self, candidates: &[u32], arity: u8) -> Ids {
        let taking: Ids = candidates
            .iter()
            .copied()
            .filter(|&symbol| {
                let symbol = &self.symbols[symbol as usize];
                parameters(&symbol.signature).is_none_or(|(required, total)| {
                    arity == facts::NO_ARITY || (required..=total).contains(&usize::from(arity))
                })
            })
            .collect();
        if taking.is_empty() {
            Ids::from_slice(candidates)
        } else {
            taking
        }
    }
}

/// The least and the greatest number of arguments: keywords count as one hash, a block not at all.
fn parameters(signature: &str) -> Option<(usize, usize)> {
    if signature.contains('…') || !signature.starts_with("def ") {
        return None;
    }
    let Some(open) = signature.find('(') else {
        return Some((0, 0));
    };
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    let (mut required, mut total, mut keywords) = (0, 0, false);
    let (mut depth, mut start) = (0_usize, open + 1);
    for (at, byte) in signature.bytes().enumerate().take(close + 1).skip(open + 1) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b',' | b')' if depth == 0 => {
                let item = signature[start..at].trim();
                start = at + 1;
                if item.is_empty() || item.starts_with('&') {
                    continue;
                }
                let name = item.trim_end_matches(|ch: char| ch != ':' && ch != ' ');
                if item.starts_with("**")
                    || name.trim_end().ends_with(':') && !item.contains(" = ")
                    || item.ends_with(':')
                {
                    keywords = true;
                } else if item.starts_with('*') || item == "..." {
                    total = usize::from(facts::NO_ARITY);
                } else {
                    total += 1;
                    required += usize::from(!item.contains('='));
                }
            }
            _ => {}
        }
    }
    Some((required, total + usize::from(keywords)))
}

#[cfg(test)]
mod tests {
    use super::parameters;

    #[test]
    fn a_head_tells_how_many_arguments_it_takes() {
        for (signature, expected) in [
            ("def save", Some((0, 0))),
            ("def save(a, b = {}, &block)", Some((1, 2))),
            ("def self.save(a, key: 1, other:)", Some((1, 2))),
            ("def save(a, **options)", Some((1, 2))),
            ("def save(a, *rest)", Some((1, 255))),
            ("def save(a = [1, 2], b)", Some((1, 2))),
            ("def save(a, …", None),
        ] {
            assert_eq!(parameters(signature), expected, "{signature}");
        }
    }
}
