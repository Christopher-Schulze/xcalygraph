//! Swift members named without their type: `self = .long(name)`, `show(.short)`. The place of the
//! member tells the type (`facts::IMPLICIT_MEMBER`); without one a single enum case or static
//! member of that name is meant.

use super::{Ids, Imports, Index, NONE, Outcome, Receiver, is_identifier, split_list};
use crate::domain::facts::{self, Binding, Ref, RefKind, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;

impl Index<'_> {
    pub(super) fn swift_implicit_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        place: &str,
    ) -> Outcome {
        let name = reference.name.as_str();
        if let Some((types, confidence)) = self.swift_place_type(file, imports, reference, place) {
            let mut found = self.swift_type_members(&types, name);
            self.retain_payload(reference, &mut found);
            if !found.is_empty() {
                return super::pick_members(self, found, confidence, reference.arity);
            }
            // `.init(name: x)` of a type that gets its initializer from the compiler.
            if name == "init" {
                return super::pick(&types, confidence);
            }
            return Outcome::Unresolved;
        }
        if name == "init" {
            return Outcome::Unresolved;
        }
        let mut found: Ids = self
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| {
                let record = &self.symbols[symbol as usize];
                self.file_type(record.file) == Some(FileType::Swift)
                    && (record.kind == SymKind::Const
                        && record.parent != NONE
                        && self.symbols[record.parent as usize].kind == SymKind::Enum
                        || record.signature.contains("static "))
            })
            .collect();
        self.retain_payload(reference, &mut found);
        super::pick(&found, Confidence::Inferred)
    }

    /// `.scope("(")` never names a case without values.
    fn retain_payload(&self, reference: &Ref, found: &mut Ids) {
        if reference.kind != RefKind::Call {
            return;
        }
        let name = reference.name.as_str();
        found.retain(|&mut symbol| {
            let record = &self.symbols[symbol as usize];
            record.kind != SymKind::Const
                || record.signature.contains(&format!("{name}("))
                || record.signature.contains(&format!("`{name}`("))
        });
    }

    /// `encode(x)` beside `encode` in the same `extension [Row]`, whose type is outside.
    pub(super) fn swift_sibling(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let caller = reference.scope? + self.base[file as usize];
        let owner = self.owner_name(caller);
        if owner.is_empty() {
            return None;
        }
        let found: Ids = self
            .by_name
            .get(reference.name.as_str())
            .into_iter()
            .flatten()
            .copied()
            .filter(|&method| {
                let symbol = &self.symbols[method as usize];
                symbol.kind == SymKind::Method
                    && self.module_of(symbol.file) == self.module_of(file)
                    && self.owner_name(method) == owner
            })
            .collect();
        (!found.is_empty())
            .then(|| super::pick_members(self, found, Confidence::Exact, reference.arity))
    }

    /// The parameter of a closure by the declaration of the function that takes it.
    pub(super) fn swift_closure_parameter(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<(Ids, Confidence)> {
        let payload = binding
            .type_name
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)?;
        let (callee, places) =
            payload.rsplit_once(&format!(",{}", facts::STEP_CLOSURE_PARAMETER))?;
        let (label, position) = places.rsplit_once('x')?;
        let position: usize = position.parse().ok()?;
        let call = super::receiver_call(
            &callee.replace(',', "."),
            scope,
            binding.line,
            binding.value_byte,
        );
        let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
            return None;
        };
        let mut found: Option<Ids> = None;
        for (target, _) in targets {
            let takers = if self.symbols[target as usize].kind.is_type() {
                self.members(target, "init").to_vec()
            } else {
                vec![target]
            };
            for taker in takers {
                let Some(types) = self.swift_closure_types(taker, label) else {
                    continue;
                };
                let written = types.split(',').nth(position).filter(|name| *name != "?")?;
                let holder = self.symbols[taker as usize].file;
                let own = taker - self.base[holder as usize];
                let (types, _) = self.resolve_type(holder, None, Some(own), written)?;
                if found.as_ref().is_some_and(|known| *known != types) {
                    return None;
                }
                found = Some(types);
            }
        }
        Some((found?, Confidence::Inferred))
    }

    /// The parameter types of the closure that a function takes under a label, or as the first
    /// one behind its brackets.
    fn swift_closure_types(&self, taker: u32, label: &str) -> Option<&str> {
        let symbol = &self.symbols[taker as usize];
        let own = taker - self.base[symbol.file as usize];
        let closures = |binding: &&Binding| {
            binding.scope == Some(own) && binding.type_name.starts_with(facts::CLOSURE_TYPES)
        };
        let mut taken = self.facts(symbol.file)?.bindings.iter().filter(closures);
        let found = if label == "last" || label.parse::<usize>().is_ok() {
            taken.min_by_key(|binding| binding.value_byte)?
        } else {
            // `where matches: (Token) -> Bool` binds `matches`.
            let written = symbol.signature.as_str();
            let inner = written
                .match_indices(label)
                .find(|&(at, _)| {
                    written[..at].ends_with(['(', ' '])
                        && written[at + label.len()..].starts_with([' ', ':', ','])
                })
                .map(|(at, _)| &written[at + label.len()..])
                .and_then(|rest| rest.strip_prefix(' '))
                .and_then(|rest| rest.split([':', ',', ')', ' ']).next())
                .unwrap_or(label);
            taken.find(|binding| *binding.name == *inner)?
        };
        found.type_name.strip_prefix(facts::CLOSURE_TYPES)
    }

    /// Cases, static members and initializers `name` of the types, extensions included.
    pub(super) fn swift_type_members(&self, types: &[u32], name: &str) -> Ids {
        let mut found: Ids = types
            .iter()
            .flat_map(|&class| self.members(class, name))
            .collect();
        found.extend(
            self.by_name
                .get(name)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&symbol| {
                    let record = &self.symbols[symbol as usize];
                    record.kind == SymKind::Const && types.contains(&record.parent)
                }),
        );
        // The case of a nested enum has the outer type for an owner.
        found.retain(|&mut symbol| {
            let record = &self.symbols[symbol as usize];
            record.kind != SymKind::Const || types.contains(&record.parent)
        });
        found.sort_unstable();
        found.dedup();
        found
    }

    fn swift_place_type(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        place: &str,
    ) -> Option<(Ids, Confidence)> {
        let scope = reference.scope;
        if place == "result" {
            let facts = self.facts(file)?;
            let written = super::scope_chain(facts, scope).find_map(|local| {
                facts
                    .bindings
                    .iter()
                    .find(|binding| binding.name.is_empty() && binding.scope == Some(local))
            })?;
            return self.resolve_type(file, Some(imports), scope, &written.type_name);
        }
        let (kind, written) = place.split_once(':')?;
        match kind {
            "type" => self.resolve_type(file, Some(imports), scope, written),
            "of" if written == "self" => self
                .owner_type(file, scope)
                .map(|types| (types, Confidence::Exact)),
            "of" => self.swift_value_type(file, imports, reference, written),
            "argument" => {
                let (callee, label) = written.rsplit_once('#')?;
                let mut call = super::receiver_call(callee, scope, reference.line, reference.byte);
                call.arity = facts::NO_ARITY;
                let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
                    return None;
                };
                let mut found: Option<Ids> = None;
                for (target, _) in targets {
                    for (taker, taken) in self.swift_parameter_types(target, label) {
                        let holder = self.symbols[taker as usize].file;
                        let own = taker - self.base[holder as usize];
                        let Some((types, _)) = self.resolve_type(holder, None, Some(own), taken)
                        else {
                            continue;
                        };
                        // Overloads take several types: the member tells which one is meant.
                        let known = found.get_or_insert_default();
                        for symbol in types {
                            if !known.contains(&symbol) {
                                known.push(symbol);
                            }
                        }
                    }
                }
                found.map(|types| (types, Confidence::Inferred))
            }
            _ => None,
        }
    }

    /// The type of `row.name` or `load().name`.
    fn swift_value_type(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &str,
    ) -> Option<(Ids, Confidence)> {
        let value = Ref {
            name: path.rsplit('.').next()?.trim_end_matches("()").into(),
            qualifier: None,
            ..reference.clone()
        };
        let chain: smallvec::SmallVec<[&str; 4]> = path.split('.').collect();
        if chain.iter().all(|part| is_identifier(part)) {
            return match self.receiver_type(file, imports, &value, &chain) {
                Receiver::Known(types, confidence) => Some((types, confidence)),
                _ => None,
            };
        }
        let steps = super::chains::receiver_steps(path)?;
        self.chain_type(file, imports, &value, &steps)
            .ok()
            .map(|types| (types, Confidence::Inferred))
    }

    /// The type that a function or the initializers of a type take under a label, or as the
    /// argument of that number.
    fn swift_parameter_types(&self, target: u32, label: &str) -> Vec<(u32, &str)> {
        let symbol = &self.symbols[target as usize];
        let mut takers = vec![target];
        if symbol.kind.is_type() {
            takers = self.members(target, "init").to_vec();
            if takers.is_empty()
                && let Some(&written) = self.field_types.get(&(target, label))
            {
                return vec![(target, written)];
            }
        }
        takers
            .into_iter()
            .filter_map(|taker| {
                let symbol = &self.symbols[taker as usize];
                let written = parameter_type(&symbol.signature, &symbol.name, label)?;
                Some((taker, written))
            })
            .collect()
    }
}

/// `Name` of the parameter `label` in `func show(_ row: Row, at name: Name? = nil)`.
fn parameter_type<'t>(signature: &'t str, name: &str, label: &str) -> Option<&'t str> {
    let open = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '<', '?']))?;
    let open = open + signature[open..].find('(')?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    let parameters = split_list(&signature[open + 1..close]);
    let labeled = |parameter: &&str| {
        parameter
            .split([' ', ':'])
            .next()
            .is_some_and(|written| written == label)
    };
    let parameter = match label.parse::<usize>() {
        // Only a parameter without a label takes an argument without one.
        Ok(number) => parameters
            .get(number)
            .copied()
            .filter(|parameter| parameter.starts_with("_ "))
            .or_else(|| parameters.iter().copied().find(|one| one.starts_with("_ ")))?,
        Err(_) => parameters.iter().find(|parameter| labeled(parameter))?,
    };
    let (_, written) = parameter.split_once(':')?;
    let written = written.split('=').next()?.trim();
    let written = [
        "inout ",
        "@escaping ",
        "borrowing ",
        "consuming ",
        "some ",
        "any ",
    ]
    .iter()
    .fold(written, |written, word| written.trim_start_matches(word));
    let end = written.find(['<', '?', '!', ' ']).unwrap_or(written.len());
    // `[Name]`, `(Name) -> Void`
    is_identifier(written[..end].rsplit('.').next()?).then_some(&written[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_are_found_by_label_and_place() {
        let show = "func show(_ row: Row, at name: a.Name? = nil, _ last: [Row], size: some Size)";
        for (label, expected) in [
            ("0", Some("Row")),
            ("at", Some("a.Name")),
            ("name", None),
            ("2", None),
            ("size", Some("Size")),
        ] {
            assert_eq!(parameter_type(show, "show", label), expected, "{label}");
        }
        assert_eq!(
            parameter_type("init?(name: Name)", "init", "name"),
            Some("Name")
        );
    }
}
