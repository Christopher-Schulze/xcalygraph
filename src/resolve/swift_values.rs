//! Swift members named without their type: `self = .long(name)`, `show(.short)`. The place of the
//! member tells the type (`facts::IMPLICIT_MEMBER`); without one a single enum case or static
//! member of that name is meant.

use super::chains::indexed_steps;
use super::swift_overloads::parameters;
use super::swift_types::Written;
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
        forms: Option<&str>,
    ) -> Outcome {
        let name = reference.name.as_str();
        // `.init(rows:)` of one type is no `.init(cells:)` of another one that fits the place.
        let retain_labeled = |found: &mut Ids| {
            if let Some(forms) = forms {
                found.retain(|&mut symbol| self.swift_takes_labels(symbol, forms));
            }
        };
        if let Some((types, confidence)) = self.swift_place_type(file, imports, reference, place) {
            let mut found = self.swift_type_members(&types, name);
            self.retain_payload(reference, &mut found);
            retain_labeled(&mut found);
            if !found.is_empty() {
                return super::pick_members(self, found, confidence, reference.arity);
            }
            // `.init(name: x)` of a type that gets its initializer from the compiler.
            if name == "init" {
                let mut made = types.clone();
                made.retain(|&mut class| self.swift_synthesized(class));
                return super::pick(if made.is_empty() { &types } else { &made }, confidence);
            }
            // The value of a closure is no result of the function around it.
            if place != "result" {
                return Outcome::Unresolved;
            }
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
        retain_labeled(&mut found);
        if found.len() > 1 {
            // A member of another package that the file does not import is not meant.
            let modules: Ids = imports
                .modules
                .iter()
                .copied()
                .chain([self.module_of(file)])
                .collect();
            let visible = self.in_modules(&found, &modules);
            if !visible.is_empty() {
                found = visible;
            }
        }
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
            // `static var long: Name` is no function either.
            let holds = record.kind == SymKind::Var && record.signature.contains("->");
            !matches!(record.kind, SymKind::Const | SymKind::Var)
                || holds
                || record.signature.contains(&format!("{name}("))
                || record.signature.contains(&format!("`{name}`("))
        });
    }

    /// `name(.short)` in a computed property of `extension Row`, which has no symbol.
    pub(super) fn swift_extended(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        if reference.scope.is_some()
            || !matches!(reference.qualifier.as_deref(), None | Some("self"))
        {
            return None;
        }
        let (line, byte) = (reference.line, reference.byte);
        let extended = self.binding(file, None, facts::SWIFT_EXTENSION, line, byte)?;
        let class = extended.type_name.as_str();
        let types = self.resolve_type(file, None, None, class);
        let mut found = types.map_or_else(Ids::new, |(types, _)| {
            self.swift_type_members(&types, &reference.name)
        });
        if found.is_empty() {
            // The type stands in another module, the extension in this one.
            let named = self.by_name.get(reference.name.as_str());
            found.extend(named.into_iter().flatten().copied().filter(|&method| {
                let home = self.symbols[method as usize].file;
                self.owner_name(method) == class && self.module_of(home) == self.module_of(file)
            }));
        }
        found.retain(|&mut method| self.symbols[method as usize].kind.is_callable());
        (!found.is_empty())
            .then(|| super::pick_members(self, found, Confidence::Exact, reference.arity))
    }

    /// `encode(x)` beside `encode` in the same `extension [Row]`, whose type is outside.
    pub(super) fn swift_sibling(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let caller = reference.scope? + self.base[file as usize];
        let owner = self.owner_name(caller);
        if owner.is_empty() {
            return None;
        }
        // The type of the project around the call, else the name of the extended one.
        let own = self.owner_type(file, reference.scope);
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
                    && match &own {
                        Some(own) => own.iter().any(|&class| self.swift_member_of(class, method)),
                        None => self.owner_name(method) == owner,
                    }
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
        let mut found: Option<Ids> = None;
        for (taker, written) in self.swift_closure_texts(file, imports, scope, binding)? {
            if self.swift_associated(&written, taker) {
                return None;
            }
            let holder = self.symbols[taker as usize].file;
            let own = taker - self.base[holder as usize];
            let (types, _) = self.resolve_type(holder, None, Some(own), &written)?;
            if found.as_ref().is_some_and(|known| *known != types) {
                return None;
            }
            found = Some(types);
        }
        Some((found?, Confidence::Inferred))
    }

    /// The parameter of a closure as each function that can take the closure writes it.
    pub(super) fn swift_closure_texts(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<Vec<(u32, String)>> {
        let payload = binding
            .type_name
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)?;
        let (callee, places) =
            payload.rsplit_once(&format!(",{}", facts::STEP_CLOSURE_PARAMETER))?;
        let (label, position) = places.rsplit_once('x')?;
        let position: usize = position.parse().ok()?;
        // `case .first(let row)` of a value
        if let Some(held) = label.strip_prefix("case.") {
            let (name, label) = held.split_once('.')?;
            let types = if callee == "self" {
                self.owner_type(file, scope)?
            } else {
                let value = super::receiver_call(callee, scope, binding.line, binding.value_byte);
                let path = callee.replace(',', ".");
                self.swift_value_type(file, imports, &value, &path)?.0
            };
            let cases = self.swift_type_members(&types, name).into_iter();
            let taken =
                cases.filter_map(|case| Some((case, self.swift_parameter(case, label)?.text)));
            return Some(taken.collect());
        }
        let call = super::receiver_call(
            &callee.replace(',', "."),
            scope,
            binding.line,
            binding.value_byte,
        );
        let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
            return None;
        };
        let mut found = Vec::new();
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
                found.push((taker, written.to_owned()));
            }
        }
        Some(found)
    }

    /// The parameter types of the closure that a function takes under a label, or as the first
    /// one behind its brackets.
    fn swift_closure_types(&self, taker: u32, label: &str) -> Option<&str> {
        let symbol = &self.symbols[taker as usize];
        let own = taker - self.base[symbol.file as usize];
        let bindings = &self.facts(symbol.file)?.bindings;
        let order = &self.named[symbol.file as usize].bindings;
        let held = |name: &str| {
            super::named_indices(order, bindings.len(), name)
                .map(|index| &bindings[index])
                .find(|binding| {
                    binding.scope == Some(own)
                        && *binding.name == *name
                        && binding.type_name.starts_with(facts::CLOSURE_TYPES)
                })
        };
        // `() -> Void` gives its closure nothing.
        let typed = |binding: &&Binding| {
            let types = binding.type_name.strip_prefix(facts::CLOSURE_TYPES);
            types.is_some_and(|types| types.contains(char::is_alphanumeric))
        };
        let parameters = parameters(&symbol.signature, &symbol.name, false)?;
        let mut closures = parameters
            .iter()
            .filter_map(|parameter| Some((parameter, held(parameter.name)?)));
        let found = if label == "last" {
            // The closure behind the brackets goes to the first one that has to be given.
            let given = closures.clone().find(|(parameter, _)| parameter.required());
            match given {
                Some((_, given)) => Some(given),
                None => closures.map(|(_, closure)| closure).find(typed),
            }
        } else if label.parse::<usize>().is_ok() {
            closures.map(|(_, closure)| closure).find(typed)
        } else {
            // `where matches: (Token) -> Bool` binds `matches`.
            closures
                .find(|(parameter, _)| parameter.label == label)
                .map(|(_, closure)| closure)
        };
        let found = found.filter(typed)?;
        found.type_name.strip_prefix(facts::CLOSURE_TYPES)
    }

    /// Cases, static members and initializers `name` of the types, extensions included.
    pub(super) fn swift_type_members(&self, types: &[u32], name: &str) -> Ids {
        // An alias has the cases of its enum.
        let types: Ids = types
            .iter()
            .flat_map(|&class| match self.symbols[class as usize].kind {
                SymKind::Alias => self.declaring_types(class),
                _ => smallvec::smallvec![class],
            })
            .collect();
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
        // The case of a nested enum has the outer type for an owner; what an extension adds has
        // no parent.
        found.retain(|&mut symbol| {
            let record = &self.symbols[symbol as usize];
            record.kind != SymKind::Const || record.parent == NONE || types.contains(&record.parent)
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
        // `extension Style where Self == Plain { static var plain: Self { .init() } }`
        if matches!(place, "result" | "type:Self" | "of:self" | "of:Self")
            && let Some(own) = self.swift_equal(file, reference, "Self")
        {
            let facts = self.facts(file)?;
            let around = super::scope_chain(facts, scope).next();
            let around = around.map(|local| local + self.base[file as usize]);
            let result = around
                .filter(|&symbol| self.symbols[symbol as usize].kind.is_callable())
                .and_then(|symbol| self.swift_result(symbol));
            if place != "result" || result.is_none_or(|result| result.text == "Self") {
                return Some((own, Confidence::Exact));
            }
        }
        if place == "result" {
            let facts = self.facts(file)?;
            let written = super::scope_chain(facts, scope).find_map(|local| {
                facts
                    .bindings
                    .iter()
                    .find(|binding| binding.name.is_empty() && binding.scope == Some(local))
            });
            if let Some(written) = written {
                return self.resolve_type(file, Some(imports), scope, &written.type_name);
            }
            // `-> Name?` has the members of `Name`.
            let result = self.swift_result(scope? + self.base[file as usize])?;
            let types = self.swift_written_types(&result)?;
            return Some((types, Confidence::Exact));
        }
        let (kind, written) = place.split_once(':')?;
        match kind {
            "type" => self.resolve_type(file, Some(imports), scope, written),
            "of" => {
                if written == "self"
                    && let Some(types) = self.owner_type(file, scope)
                {
                    return Some((types, Confidence::Exact));
                }
                let value = || {
                    let steps = indexed_steps(written)?;
                    self.swift_written(file, imports, reference, &steps)
                };
                // `init() where Style == Plain { self.style = .init() }`
                if let Some(value) = value()
                    && is_identifier(&value.text)
                    && let Some(types) = self.swift_equal(file, reference, &value.text)
                {
                    return Some((types, Confidence::Exact));
                }
                self.swift_value_type(file, imports, reference, written)
                    .or_else(|| {
                        let value = value()?;
                        Some((self.swift_written_types(&value)?, Confidence::Inferred))
                    })
            }
            "item" => {
                let list = self.swift_list(file, imports, reference, written)?;
                let types = self.swift_item_types(&list).or_else(|| {
                    // `tokens[range] == [.end]`: the index is a range.
                    written
                        .ends_with("[]")
                        .then(|| self.swift_written_types(&list))
                        .flatten()
                })?;
                Some((types, Confidence::Inferred))
            }
            "argument" => {
                let (callee, label) = written.rsplit_once('#')?;
                let mut call = super::receiver_call(callee, scope, reference.line, reference.byte);
                call.arity = facts::NO_ARITY;
                let mut called = self.resolve_ref(file, imports, &call);
                if !matches!(called, Outcome::Targets(..))
                    && let Some(added) = self.swift_value_member(file, imports, &call, None)
                {
                    // A function that an extension adds to a standard type.
                    called = added;
                }
                let Outcome::Targets(targets, _) = called else {
                    return self.swift_list_argument(file, imports, reference, callee, label);
                };
                let targets: Ids = targets.iter().map(|&(target, _)| target).collect();
                self.swift_taken(&targets, label)
            }
            "within" => {
                let (member, around) = written.split_once(';')?;
                let (name, label) = member.rsplit_once('#')?;
                let _guard = super::DepthGuard::enter()?;
                let (types, _) = self.swift_place_type(file, imports, reference, around)?;
                self.swift_taken(&self.swift_type_members(&types, name), label)
            }
            _ => None,
        }
    }

    /// The types that functions, cases or initializers take under a label.
    fn swift_taken(&self, targets: &[u32], label: &str) -> Option<(Ids, Confidence)> {
        let mut found: Option<Ids> = None;
        for &target in targets {
            for (taker, taken) in self.swift_parameter_types(target, label) {
                if self.swift_associated(&taken, taker) {
                    continue;
                }
                let holder = self.symbols[taker as usize].file;
                let own = taker - self.base[holder as usize];
                let Some((types, _)) = self.resolve_type(holder, None, Some(own), &taken) else {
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

    /// The type of `row.name` or `load().name`.
    pub(super) fn swift_value_type(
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
    fn swift_parameter_types(&self, target: u32, label: &str) -> Vec<(u32, String)> {
        let symbol = &self.symbols[target as usize];
        let mut takers = vec![target];
        if symbol.kind.is_type() {
            takers = self.members(target, "init").to_vec();
        }
        let mut taken: Vec<(u32, String)> = takers
            .into_iter()
            .filter_map(|taker| {
                let symbol = &self.symbols[taker as usize];
                let written = parameter_type(&symbol.signature, &symbol.name, label)
                    .map(str::to_owned)
                    .or_else(|| {
                        let text = self.swift_parameter(taker, label)?.text;
                        text.split('.').all(is_identifier).then_some(text)
                    })?;
                Some((taker, written))
            })
            .collect();
        if taken.is_empty() {
            let field = self.swift_memberwise(target, label);
            taken.extend(field.map(|(class, written)| (class, written.to_owned())));
        }
        taken
    }

    /// The written type of the place that a list literal goes to.
    fn swift_list(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        place: &str,
    ) -> Option<Written> {
        if place == "result" {
            let function = reference.scope? + self.base[file as usize];
            return self.swift_result(function);
        }
        let (kind, written) = place.split_once(':')?;
        match kind {
            "type" => Some(self.swift_text_at(written, file, reference)),
            "of" => self.swift_written(file, imports, reference, &indexed_steps(written)?),
            "argument" => {
                let (callee, label) = written.rsplit_once('#')?;
                let mut call =
                    super::receiver_call(callee, reference.scope, reference.line, reference.byte);
                call.arity = facts::NO_ARITY;
                let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
                    return None;
                };
                targets.iter().find_map(|&(target, _)| {
                    let taken = if self.symbols[target as usize].kind.is_type() {
                        let inits = self.members(target, "init");
                        inits
                            .iter()
                            .find_map(|&init| self.swift_parameter(init, label))
                    } else {
                        self.swift_parameter(target, label)
                    };
                    taken.or_else(|| {
                        let (class, written) = self.swift_memberwise(target, label)?;
                        Some(self.swift_field(class, written))
                    })
                })
            }
            _ => None,
        }
    }

    /// `tokens.append(.end)`, `tokens[1 ..< 3].contains(.end)`: what a list takes is an element.
    fn swift_list_argument(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        callee: &str,
        label: &str,
    ) -> Option<(Ids, Confidence)> {
        let (path, method) = callee.rsplit_once('.')?;
        let element = matches!(
            (method, label),
            ("append" | "contains" | "insert" | "remove" | "update", "0")
                | ("firstIndex" | "index" | "lastIndex", "of")
        );
        if !element {
            return None;
        }
        let list = self.swift_written(file, imports, reference, &indexed_steps(path)?)?;
        let types = self.swift_item_types(&list).or_else(|| {
            path.ends_with("[]")
                .then(|| self.swift_written_types(&list))
                .flatten()
        })?;
        Some((types, Confidence::Inferred))
    }
}

/// `Name` of the parameter `label` in `func show(_ row: Row, at name: Name? = nil)`.
fn parameter_type<'t>(signature: &'t str, name: &str, label: &str) -> Option<&'t str> {
    let open = super::swift_overloads::opening(signature, name)?;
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
