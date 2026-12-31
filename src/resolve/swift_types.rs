//! Written types of Swift values, those of the standard library included: `[Token]` for
//! `formatter.tokens`, `Int` for `formatter.endOfScope(at: 1)`. They lead to the elements of
//! lists and to the methods that an `extension` of the project adds to a standard type.

use super::chains::{Step, indexed_steps};
use super::swift_overloads::{element, opening, parameters, plain_type, type_variables};
use super::{Ids, Imports, Index, NONE, Outcome, Targets, is_identifier, scope_chain};
use crate::domain::facts::{self, Binding, FULL_TYPE_PREFIX, Ref, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;
use crate::extract::engine::without_type_arguments;
use std::borrow::Cow;

/// Protocols of every list, whose extensions its values have.
const LISTS: &[&str] = &[
    "BidirectionalCollection",
    "Collection",
    "MutableCollection",
    "RandomAccessCollection",
    "RangeReplaceableCollection",
    "Sequence",
];
const TEXTS: &[&str] = &[
    "BidirectionalCollection",
    "Collection",
    "RangeReplaceableCollection",
    "Sequence",
    "StringProtocol",
];
const INTEGERS: &[&str] = &[
    "BinaryInteger",
    "Comparable",
    "FixedWidthInteger",
    "Numeric",
    "SignedInteger",
    "Strideable",
];

/// A written type and the file and scope whose names it uses.
#[derive(Clone)]
pub(super) struct Written {
    pub text: String,
    pub(super) file: u32,
    pub(super) scope: Option<u32>,
}

/// A property that an extension adds: the file, the extended type and the written type.
pub(super) type Property<'t> = (u32, &'t str, &'t str);

impl Index<'_> {
    /// The method of `index.moved(in: x)` with `extension Int`, `rows[0].show()` and `show()` in
    /// a computed property of an extension, by the written type of the receiver.
    pub(super) fn swift_value_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        identity: Option<&str>,
    ) -> Option<Outcome> {
        let value = match reference.qualifier.as_deref() {
            Some(qualifier) => {
                self.swift_written(file, imports, reference, &indexed_steps(qualifier)?)?
            }
            None => {
                // `body(row)` of a closure that the function takes.
                let held = self.binding(
                    file,
                    reference.scope,
                    &reference.name,
                    reference.line,
                    reference.byte,
                );
                if held.is_some_and(|held| {
                    held.scope.is_some()
                        && (!held.declared || held.type_name.starts_with(facts::CLOSURE_TYPES))
                }) {
                    return None;
                }
                self.swift_own(file, reference)?
            }
        };
        let bound = self.swift_constrained(file, reference, &value);
        let mut found = match &bound {
            Some(bounds) => bounds
                .iter()
                .flat_map(|bound| self.swift_methods(bound, &reference.name))
                .collect(),
            None => self.swift_methods(&value, &reference.name),
        };
        if let Some(identity) = identity {
            // Other labels name another method, here or in a class above.
            let named = |symbol: u32| self.source_identity_matches(symbol, reference, identity);
            found.retain(|&mut symbol| named(symbol));
            if found.is_empty()
                && let Some(types) = self.swift_written_types(&value)
            {
                let above = types.iter().flat_map(|&class| self.declaring_types(class));
                let mut above = above.map(|class| -> Ids {
                    let own = self.members_direct(class, reference.name.as_str());
                    own.iter().copied().filter(|&one| named(one)).collect()
                });
                found = above.find(|own| !own.is_empty()).unwrap_or_default();
            }
        }
        if found.is_empty() && *reference.name == *"init" {
            // `self.init(base: 1)` of the initializer that the compiler writes.
            let mut made = self.swift_written_types(&value)?;
            made.retain(|&mut class| self.swift_synthesized(class));
            let own = reference.qualifier.as_deref() == Some("self");
            let confidence = if own {
                Confidence::Exact
            } else {
                Confidence::Inferred
            };
            return (!made.is_empty()).then(|| super::pick(&made, confidence));
        }
        // What an extension gives by default stands behind the protocol itself.
        if found.len() > 1 {
            let all = found.clone();
            found.retain(|&mut member| {
                let asked = self.swift_requirement(member);
                asked.is_none_or(|asked| !all.contains(&asked))
            });
        }
        (!found.is_empty())
            .then(|| super::pick_members(self, found, Confidence::Inferred, reference.arity))
    }

    /// The type that `where Self == Plain` of a function or extension around a reference names.
    pub(super) fn swift_equal(&self, file: u32, reference: &Ref, name: &str) -> Option<Ids> {
        let base = self.base[file as usize];
        let own = scope_chain(self.facts(file)?, reference.scope)
            .find_map(|local| self.swift_constraint(base + local, facts::SWIFT_WHERE, name));
        let name = format!("{}{name}", facts::SWIFT_WHERE);
        let bound =
            own.or_else(|| self.binding(file, None, &name, reference.line, reference.byte))?;
        let (types, _) = self.resolve_type(file, None, None, &bound.type_name)?;
        let one = |&class: &u32| self.symbols[class as usize].kind != SymKind::Iface;
        types.iter().all(one).then_some(types)
    }

    /// What an extension around a reference asks of a type parameter that a value has: `Row` for
    /// `P` in `extension Pair where P: Row`.
    fn swift_constrained(
        &self,
        file: u32,
        reference: &Ref,
        value: &Written,
    ) -> Option<Vec<Written>> {
        let (text, _) = plain_type(&value.text);
        if !text.starts_with(char::is_uppercase) || !text.split('.').all(is_identifier) {
            return None;
        }
        let name = format!("{}{text}", facts::SWIFT_WHERE);
        let bound = self.binding(file, None, &name, reference.line, reference.byte)?;
        let bounds = bound.type_name.split('&').map(|one| Written {
            text: one.trim().to_owned(),
            file,
            scope: None,
        });
        Some(bounds.collect())
    }

    /// Puts the requirement of a protocol in front of the method of an extension that fills it by
    /// default, where the receiver is a value of the protocol: `self` in another extension of it,
    /// a value of `any Shape` or of `T: Shape`.
    pub(super) fn swift_dispatch(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        targets: &mut super::Targets,
    ) {
        let [(target, confidence)] = targets.as_slice() else {
            return;
        };
        let (target, confidence) = (*target, *confidence);
        let Some(requirement) = self.swift_requirement(target) else {
            return;
        };
        let value = match reference.qualifier.as_deref() {
            None => self.swift_own(file, reference),
            Some(qualifier) => indexed_steps(qualifier)
                .and_then(|steps| self.swift_written(file, imports, reference, &steps)),
        };
        let open = value.is_some_and(|value| {
            let (text, _) = plain_type(&value.text);
            let variable = value.scope.is_some()
                && self
                    .swift_bounds(value.file, value.scope, base(text).as_ref())
                    .is_some();
            variable
                || self.swift_written_types(&value).is_some_and(|types| {
                    let all = |&class: &u32| self.symbols[class as usize].kind == SymKind::Iface;
                    !types.is_empty() && types.iter().all(all)
                })
        });
        if open {
            *targets =
                smallvec::smallvec![(requirement, confidence), (target, Confidence::Inferred)];
        }
    }

    /// Whether the compiler gives a struct its initializer: its body declares none, whatever
    /// extensions add.
    pub(super) fn swift_synthesized(&self, class: u32) -> bool {
        self.symbols[class as usize].kind == SymKind::Struct
            && self
                .members(class, "init")
                .iter()
                .all(|&init| self.symbols[init as usize].parent != class)
    }

    /// The property that an argument of the initializer of the compiler sets, with its type and
    /// the struct: `target` is the struct or one of the initializers that an extension adds.
    pub(super) fn swift_memberwise(&self, target: u32, label: &str) -> Option<(u32, &str)> {
        let record = &self.symbols[target as usize];
        let types: Ids = if record.kind.is_type() {
            smallvec::smallvec![target]
        } else if *record.name == *"init" {
            let own = target - self.base[record.file as usize];
            self.owner_type(record.file, Some(own))?
        } else {
            return None;
        };
        types
            .into_iter()
            .filter(|&class| self.swift_synthesized(class))
            .find_map(|class| Some((class, *self.field_types.get(&(class, label))?)))
    }

    /// Whether a method belongs to a type and to no other one of the same name: an extension names
    /// the whole path, `Row.Cell` and no `Cell` of `Table`.
    pub(super) fn swift_member_of(&self, class: u32, method: u32) -> bool {
        let record = &self.symbols[method as usize];
        if record.parent != NONE {
            return record.parent == class;
        }
        self.swift_named_by(class, self.swift_owner(method))
    }

    /// The members `name` that extensions in other modules add to a type: the name of the type
    /// there has to mean this one.
    #[cfg(feature = "lang-swift")]
    pub(super) fn swift_from_modules(&self, class: u32, name: &str) -> Ids {
        let added = self.swift_added.get_or_init(|| {
            let mut added: super::HashMap<_, Ids> = super::HashMap::default();
            for (id, symbol) in self.symbols.iter().enumerate() {
                if symbol.parent == NONE
                    && symbol.kind == SymKind::Method
                    && self.file_type(symbol.file) == Some(FileType::Swift)
                {
                    let owner = self.swift_owner(id as u32);
                    if !owner.is_empty() {
                        let key = (owner, symbol.name.as_str());
                        added.entry(key).or_default().push(id as u32);
                    }
                }
            }
            added
        });
        let record = &self.symbols[class as usize];
        let module = self.module_of(record.file);
        let Some(methods) = added.get(&(record.name.as_str(), name)) else {
            return Ids::new();
        };
        methods
            .iter()
            .copied()
            .filter(|&method| {
                let home = self.symbols[method as usize].file;
                self.module_of(home) != module
                    && self
                        .resolve_type(
                            home,
                            self.file_imports.get(home as usize),
                            None,
                            &record.name,
                        )
                        .is_some_and(|(types, _)| types.contains(&class))
            })
            .collect()
    }

    /// The types around a place, the innermost first: a nested type sees what the types around it
    /// declare, wherever an extension of them is written.
    pub(super) fn swift_around(&self, file: u32, scope: Option<u32>) -> Ids {
        self.swift_outward(self.owner_type(file, scope).unwrap_or_default())
    }

    fn swift_outward(&self, start: Ids) -> Ids {
        let mut around = start;
        let mut at = 0;
        while at < around.len() {
            let class = around[at];
            at += 1;
            let record = &self.symbols[class as usize];
            let base = self.base[record.file as usize];
            let outer = if record.parent != NONE {
                self.owner_type(record.file, Some(record.parent - base))
            } else {
                let owner = self.swift_owner(class);
                (!owner.is_empty())
                    .then(|| self.resolve_type(record.file, None, None, owner))
                    .flatten()
                    .map(|(types, _)| types)
            };
            for class in outer.into_iter().flatten() {
                if !around.contains(&class) {
                    around.push(class);
                }
            }
        }
        around
    }

    /// Whether a place can name a type without the types around it: a nested one only inside of
    /// those, a local one only in its function.
    pub(super) fn swift_visible_type(&self, file: u32, scope: Option<u32>, class: u32) -> bool {
        let record = &self.symbols[class as usize];
        let owner = self.swift_owner(class);
        if scope.is_none()
            || self.file_type(record.file) != Some(FileType::Swift)
            || record.parent == NONE && owner.is_empty()
        {
            return true;
        }
        if record.parent != NONE && !self.symbols[record.parent as usize].kind.is_type() {
            return record.file == file
                && self.facts(file).is_some_and(|facts| {
                    let base = self.base[file as usize];
                    scope_chain(facts, scope).any(|local| base + local == record.parent)
                });
        }
        self.swift_around(file, scope).iter().any(|&around| {
            self.declaring_types(around).iter().any(|&outer| {
                if record.parent == NONE {
                    self.swift_named_by(outer, owner)
                } else {
                    outer == record.parent
                }
            })
        })
    }

    /// What a type parameter or associated type `name` around a place has to be: `Row` of
    /// `<T: Row>`, `where T: Row` and `associatedtype T: Row`, each with its file; an empty list
    /// for one without a constraint, nothing if none has the name.
    pub(super) fn swift_bounds(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
    ) -> Option<Vec<(String, u32)>> {
        scope?;
        let base = self.base[file as usize];
        let declared = scope_chain(self.facts(file)?, scope)
            .find_map(|local| self.swift_declared_bounds(base + local, name));
        declared.or_else(|| {
            self.swift_around(file, scope).iter().find_map(|&class| {
                self.declaring_types(class)
                    .iter()
                    .find_map(|&class| self.swift_declared_bounds(class, name))
            })
        })
    }

    /// Whether a receiver names no single type: `self`, `Self` and a type parameter. Extensions
    /// add to its members and conforming types implement them, so it is typed like a value.
    pub(super) fn swift_open_type(&self, file: u32, scope: Option<u32>, name: &str) -> bool {
        self.file_type(file) == Some(FileType::Swift)
            && (matches!(name, "self" | "Self")
                || name.starts_with(char::is_uppercase)
                    && self.swift_bounds(file, scope, name).is_some())
    }

    /// The binding that a function or protocol has for a constraint of `name`, one of
    /// `facts::SWIFT_WHERE` and `facts::SWIFT_ASSOCIATED` in front.
    fn swift_constraint(&self, symbol: u32, form: &str, name: &str) -> Option<&Binding> {
        let file = self.symbols[symbol as usize].file;
        let name = format!("{form}{name}");
        let bindings = &self.facts(file)?.bindings;
        let own = symbol - self.base[file as usize];
        super::named_indices(&self.named[file as usize].bindings, bindings.len(), &name)
            .map(|index| &bindings[index])
            .find(|binding| binding.scope == Some(own) && *binding.name == *name)
    }

    fn swift_declared_bounds(&self, symbol: u32, name: &str) -> Option<Vec<(String, u32)>> {
        let record = &self.symbols[symbol as usize];
        let bound = |written: &str| -> Vec<(String, u32)> {
            written
                .split('&')
                .map(|one| base(plain_type(one).0).into_owned())
                .filter(|one| !one.is_empty())
                .map(|one| (one, record.file))
                .collect()
        };
        if record.kind == SymKind::Iface {
            return self
                .swift_constraint(symbol, facts::SWIFT_ASSOCIATED, name)
                .map(|binding| bound(&binding.type_name));
        }
        let signature = record.signature.as_str();
        if !signature.contains('<') && !name.contains('.') {
            return None;
        }
        // `T` or `T: Row & Cell`
        let named = |part: &str| {
            let (one, written) = part.split_once(':').unwrap_or((part, ""));
            (one.trim() == name).then(|| bound(written))
        };
        // `P.Item` stands in the `where` clause alone.
        let path = name.contains('.');
        let mut bounds = if path {
            Vec::new()
        } else {
            type_variables(signature, &record.name)
                .split(',')
                .find_map(named)?
        };
        if signature.ends_with('…') {
            let clause = self.swift_constraint(symbol, facts::SWIFT_WHERE, name);
            bounds.extend(
                clause
                    .into_iter()
                    .flat_map(|clause| bound(&clause.type_name)),
            );
            return (!path || !bounds.is_empty()).then_some(bounds);
        }
        let clause = signature
            .rsplit_once(" where ")
            .map_or("", |(_, clause)| clause);
        bounds.extend(clause.split(',').filter_map(named).flatten());
        (!path || !bounds.is_empty()).then_some(bounds)
    }

    /// `format(1)` inside of a type nested in `Math`: a static method that a type around it has.
    pub(super) fn swift_outer_member(
        &self,
        file: u32,
        reference: &Ref,
        identity: Option<&str>,
    ) -> Option<Outcome> {
        let own = self.swift_written_types(&self.swift_own(file, reference)?)?;
        let around = self.swift_outward(own.clone());
        around
            .iter()
            .filter(|class| !own.contains(class))
            .find_map(|&class| {
                let mut found = self.members(class, &reference.name);
                found.retain(|&mut method| {
                    let symbol = &self.symbols[method as usize];
                    symbol.kind.is_callable()
                        && (symbol.signature.contains("static ")
                            || symbol.signature.contains("class func "))
                        && identity.is_none_or(|identity| {
                            self.source_identity_matches(method, reference, identity)
                        })
                });
                (!found.is_empty())
                    .then(|| super::pick_members(self, found, Confidence::Exact, reference.arity))
            })
    }

    /// Leaves out the types that a place cannot name so: a nested type of another one, and every
    /// type behind a type parameter of the same name.
    pub(super) fn swift_retain_named(&self, file: u32, reference: &Ref, targets: &mut Targets) {
        let types = |target: u32| {
            let symbol = self.symbols.get(target as usize);
            symbol.is_some_and(|symbol| symbol.kind.is_type())
        };
        if !targets.iter().any(|&(target, _)| types(target)) {
            return;
        }
        let variable = self
            .swift_bounds(file, reference.scope, &reference.name)
            .is_some();
        // What the types around a place declare hides the types of the module, also in an
        // extension of another file.
        let several = self.types_by_name.get(reference.name.as_str());
        if !variable
            && reference.qualifier.is_none()
            && several.is_some_and(|named| named.len() > 1)
        {
            let around = self.swift_around(file, reference.scope);
            let nested = self.swift_nested(&around, &reference.name);
            if !nested.is_empty() {
                *targets = nested
                    .into_iter()
                    .map(|class| (class, Confidence::Exact))
                    .collect();
                return;
            }
        }
        targets.retain(|&mut (target, _)| {
            !types(target) || !variable && self.swift_visible_type(file, reference.scope, target)
        });
    }

    /// Whether the first name of a receiver is a type parameter that nothing in the project
    /// constrains: `Element.name(for: value)` says nothing then.
    pub(super) fn swift_unbound(&self, file: u32, reference: &Ref) -> bool {
        let head = reference
            .qualifier
            .as_deref()
            .and_then(|qualifier| qualifier.split(['.', '(', '?', '[']).next())
            .filter(|head| head.starts_with(char::is_uppercase));
        head.is_some_and(|head| {
            self.swift_bounds(file, reference.scope, head)
                .is_some_and(|bounds| {
                    !bounds
                        .iter()
                        .any(|(bound, home)| self.resolve_type(*home, None, None, bound).is_some())
                })
        })
    }

    /// The path that the extension around a symbol names.
    fn swift_owner(&self, symbol: u32) -> &'static str {
        let record = &self.symbols[symbol as usize];
        let local = symbol - self.base[record.file as usize];
        self.facts(record.file)
            .and_then(|facts| facts.symbols.get(local as usize))
            .map_or("", |symbol| symbol.owner.as_str())
    }

    /// Whether a path means the type: `Row.Cell` or `Shop.Row.Cell` with the module in front.
    pub(super) fn swift_named_by(&self, class: u32, path: &str) -> bool {
        let mut rest = path;
        let mut current = class;
        loop {
            let record = &self.symbols[current as usize];
            let Some(front) = rest.strip_suffix(record.name.as_str()) else {
                return false;
            };
            // A type written in an extension stands below the path of that one.
            let around = if record.parent == NONE {
                self.swift_owner(current)
            } else {
                ""
            };
            if record.parent == NONE && around.is_empty() {
                let module = front.strip_suffix('.').unwrap_or(front);
                return module.is_empty()
                    || front.ends_with('.')
                        && self.modules.get(&format!("swift:{module}")).is_some();
            }
            let Some(front) = front.strip_suffix('.') else {
                return false;
            };
            if record.parent == NONE {
                return front == around;
            }
            (rest, current) = (front, record.parent);
        }
    }

    /// Whether an extension of one of the types declares this type: `extension Row { struct Cell`.
    pub(super) fn swift_nested_in(&self, nested: u32, outers: &[u32]) -> bool {
        let around = self.swift_owner(nested);
        !around.is_empty()
            && outers
                .iter()
                .any(|&outer| self.swift_named_by(outer, around))
    }

    /// Leaves out the functions that a parameter or property of a function type hides: `body(1)`
    /// runs what it holds. The methods of the type that has the property stay.
    pub(super) fn swift_retain_visible(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        targets: &mut Targets,
    ) {
        let held = self.binding(
            file,
            reference.scope,
            &reference.name,
            reference.line,
            reference.byte,
        );
        let Some((held, scope)) = held
            .filter(|held| held.declared)
            .and_then(|held| Some((held, held.scope?)))
        else {
            return;
        };
        let function = held.type_name.starts_with(facts::CLOSURE_TYPES)
            || self
                .resolve_type(file, Some(imports), held.scope, &held.type_name)
                .is_some_and(|(types, _)| {
                    types.iter().any(|&class| {
                        let class = &self.symbols[class as usize];
                        class.kind == SymKind::Alias && class.signature.contains("->")
                    })
                });
        if function {
            let holder = scope + self.base[file as usize];
            let property = self.symbols[holder as usize].kind.is_type();
            targets.retain(|&mut (target, _)| property && self.swift_member_of(holder, target));
        }
    }

    /// Whether Swift hides a type from a file: a `private` one of another file.
    pub(super) fn swift_hidden(&self, file: u32, class: u32) -> bool {
        let record = &self.symbols[class as usize];
        record.file != file
            && self.file_type(record.file) == Some(FileType::Swift)
            && record
                .signature
                .split_whitespace()
                .take_while(|word| {
                    !matches!(
                        *word,
                        "actor" | "class" | "enum" | "protocol" | "struct" | "typealias"
                    )
                })
                .any(|word| matches!(word, "fileprivate" | "private"))
    }

    /// The types of the project that a value has; none for a type parameter.
    pub(super) fn swift_written_types(&self, value: &Written) -> Option<Ids> {
        let (text, _) = plain_type(&value.text);
        let name = base(text);
        // `Row.Type` has the initializers and static members of `Row`.
        let name = name.strip_suffix(".Type").unwrap_or(&name);
        let variable = value.scope.is_some_and(|scope| {
            self.swift_associated(name, scope + self.base[value.file as usize])
        });
        if variable {
            return None;
        }
        self.resolve_type(value.file, None, value.scope, name)
            .map(|(types, _)| types)
    }

    /// The written type of a property.
    pub(super) fn swift_field(&self, owner: u32, written: &str) -> Written {
        let home = self.symbols[owner as usize].file;
        Written {
            text: written
                .strip_prefix(FULL_TYPE_PREFIX)
                .unwrap_or(written)
                .to_owned(),
            file: home,
            scope: Some(owner - self.base[home as usize]),
        }
    }

    /// The types of the project that the elements of a list have, or of the list literal that a
    /// type takes: `init(arrayLiteral elements: Element...)`.
    pub(super) fn swift_item_types(&self, value: &Written) -> Option<Ids> {
        let (text, _) = plain_type(&value.text);
        if let Some(item) = list_element(text) {
            return self.swift_written_types(&self.swift_text(item, value));
        }
        let types = self.swift_written_types(value)?;
        types
            .iter()
            .flat_map(|&class| self.members(class, "init"))
            .find_map(|init| self.swift_parameter(init, "arrayLiteral"))
            .and_then(|items| self.swift_written_types(&items))
    }

    /// Another type that is written where `beside` is.
    pub(super) fn swift_text(&self, text: &str, beside: &Written) -> Written {
        Written {
            text: text.to_owned(),
            file: beside.file,
            scope: beside.scope,
        }
    }

    /// A type that is written at a reference.
    pub(super) fn swift_text_at(&self, text: &str, file: u32, reference: &Ref) -> Written {
        Written {
            text: text.to_owned(),
            file,
            scope: reference.scope,
        }
    }

    /// The written type of the parameter of a function that takes a label, or as the argument of
    /// that number.
    pub(super) fn swift_parameter(&self, taker: u32, label: &str) -> Option<Written> {
        let record = self.symbols.get(taker as usize)?;
        let case = record.kind == SymKind::Const;
        let parameters = parameters(&record.signature, &record.name, case)?;
        let parameter = match label.parse::<usize>() {
            // Only a parameter without a label takes an argument without one.
            Ok(number) => parameters
                .get(number)
                .filter(|parameter| parameter.label == "_"),
            Err(_) => parameters.iter().find(|parameter| parameter.label == label),
        }?;
        let own = taker - self.base[record.file as usize];
        let text = if parameter.written.is_empty() {
            // A long signature keeps the names alone. The parameter is the first binding of its
            // name; `surface_hash` covers the declared ones, so a new type reaches this file.
            let bindings = &self.facts(record.file)?.bindings;
            let order = &self.named[record.file as usize].bindings;
            let written = super::named_indices(order, bindings.len(), parameter.name)
                .map(|index| &bindings[index])
                .filter(|binding| {
                    binding.declared
                        && binding.scope == Some(own)
                        && *binding.name == *parameter.name
                })
                .min_by_key(|binding| binding.value_byte)?
                .type_name
                .as_str();
            written.strip_prefix(FULL_TYPE_PREFIX).unwrap_or(written)
        } else {
            parameter.written
        };
        Some(Written {
            text: text.to_owned(),
            file: record.file,
            scope: Some(own),
        })
    }

    /// The written type of `formatter.tokens[0]` or `load().name`.
    pub(super) fn swift_written(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        steps: &[Step<'_>],
    ) -> Option<Written> {
        let _guard = super::DepthGuard::enter()?;
        let (first, rest) = steps.split_first()?;
        let head = self.swift_head(file, imports, reference, first)?;
        rest.iter()
            .try_fold(head, |value, step| self.swift_step(&value, step))
    }

    fn swift_head(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        first: &Step<'_>,
    ) -> Option<Written> {
        let scope = reference.scope;
        let name = first.name;
        let here = |text: &str| Written {
            text: text.to_owned(),
            file,
            scope,
        };
        if matches!(name, "self" | "Self") {
            return self.swift_own(file, reference);
        }
        if name == "super" {
            let own = self.swift_written_types(&self.swift_own(file, reference)?)?;
            let above = own.iter().filter_map(|class| self.supertypes.get(class));
            let class = |class: &&u32| self.symbols[**class as usize].kind == SymKind::Class;
            return self.swift_named(*above.flatten().find(class)?);
        }
        if name.starts_with(char::is_uppercase) {
            // `Value.name(for: value)` in `extension Flag where Value: Flagged`
            let constrained = format!("{}{name}", facts::SWIFT_WHERE);
            let bound = self.binding(file, None, &constrained, reference.line, reference.byte);
            if let Some(bound) = bound {
                return Some(Written {
                    text: bound.type_name.split('&').next()?.to_owned(),
                    file,
                    scope: None,
                });
            }
            // `Row(1)`, `Row.first`, `String(row)`
            return Some(
                self.resolve_type(file, Some(imports), scope, name)
                    .and_then(|(types, _)| self.swift_named(*types.first()?))
                    .unwrap_or_else(|| here(name)),
            );
        }
        if first.call {
            let call = super::receiver_call(name, scope, reference.line, reference.byte);
            if let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) {
                let called: Ids = targets.iter().map(|&(target, _)| target).collect();
                return self.swift_results(&called);
            }
        } else if let Some(binding) = self
            .binding(file, scope, name, reference.line, reference.byte)
            // `let sample = "a"` outside of functions binds the name inside its own symbol.
            .or_else(|| self.member_binding(file, scope, name))
        {
            let written = binding.type_name.as_str();
            if let Some(kept) = written.strip_prefix(FULL_TYPE_PREFIX) {
                return Some(here(kept));
            }
            if written.split('.').all(is_identifier) {
                return Some(here(written));
            }
            if let Some((types, _)) = self.binding_type(file, imports, scope, binding) {
                return self.swift_named(*types.first()?);
            }
            // `$0` of a closure that takes a `String`
            if written.starts_with(facts::CHAIN_QUALIFIER_PREFIX) {
                let texts = self.swift_closure_texts(file, imports, scope, binding)?;
                let (taker, text) = texts.first()?;
                let same = texts.iter().all(|(_, other)| other == text);
                let home = self.symbols[*taker as usize].file;
                return same.then(|| Written {
                    text: text.clone(),
                    file: home,
                    scope: Some(taker - self.base[home as usize]),
                });
            }
            // `let end = formatter.endOfScope(at: 1)`
            let path = written
                .strip_prefix(facts::TYPEOF_PREFIX)
                .unwrap_or(written);
            let made = Ref {
                line: binding.line,
                byte: binding.value_byte,
                ..reference.clone()
            };
            return self.swift_written(file, imports, &made, &indexed_steps(path)?);
        }
        self.swift_step(&self.swift_own(file, reference)?, first)
    }

    /// The type around the reference. A computed property of an `extension` is no symbol: the
    /// name of the extension is bound over its body.
    pub(super) fn swift_own(&self, file: u32, reference: &Ref) -> Option<Written> {
        if let Some(own) = self.swift_equal(file, reference, "Self") {
            return self.swift_named(*own.first()?);
        }
        let facts = self.facts(file)?;
        let around = scope_chain(facts, reference.scope)
            .find(|&local| facts.symbols[local as usize].kind().is_type());
        if let Some(local) = around {
            return self.swift_named(self.base[file as usize] + local);
        }
        let extended = self.binding(
            file,
            reference.scope,
            facts::SWIFT_EXTENSION,
            reference.line,
            reference.byte,
        )?;
        Some(Written {
            text: extended.type_name.to_string(),
            file,
            scope: None,
        })
    }

    fn swift_named(&self, class: u32) -> Option<Written> {
        let symbol = self.symbols.get(class as usize)?;
        Some(Written {
            text: symbol.name.to_string(),
            file: symbol.file,
            scope: (symbol.parent != NONE).then(|| symbol.parent - self.base[symbol.file as usize]),
        })
    }

    /// The type of a member of a value.
    fn swift_step(&self, value: &Written, step: &Step<'_>) -> Option<Written> {
        let (text, _) = plain_type(&value.text);
        let same = |text: String| Written {
            text,
            file: value.file,
            scope: value.scope,
        };
        if let Some(real) = self.swift_aliased(value) {
            return self.swift_step(&real, step);
        }
        if step.name == facts::STEP_INDEX {
            return Some(same(list_element(text)?.to_owned()));
        }
        if matches!(step.name, "bigEndian" | "littleEndian" | "byteSwapped") {
            return Some(value.clone());
        }
        // A dictionary gives pairs of a key and a value.
        let pairs = text.starts_with('[') && element(text).is_none();
        let member = list_element(text)
            .and_then(|item| list_member(item, step.name))
            .filter(|member| !pairs || member == "Int")
            .or_else(|| sequence_member(text, step.name));
        if let Some(member) = member {
            return Some(same(member));
        }
        if step.call
            && let Some(result) = self.swift_results(&self.swift_methods(value, step.name))
        {
            return Some(result);
        }
        let types = self.swift_written_types(value);
        if !step.call
            && let Some(added) = self.swift_property(value, types.as_deref(), step.name)
        {
            return Some(added);
        }
        let types = types?;
        // `Row.Cell(1)`, `Row.Cell.first`
        if let Some(&nested) = self.swift_nested(&types, step.name).first() {
            return self.swift_named(nested);
        }
        if step.call {
            // `Token.space(" ")` is a value of its enum.
            let cases = self.swift_type_members(&types, step.name);
            let case = cases
                .into_iter()
                .find(|&case| self.swift_takes_values(case, step.name))?;
            return self.swift_constant(case);
        }
        let field = types
            .iter()
            .flat_map(|&class| self.declaring_types(class))
            .find_map(|owner| Some((owner, *self.field_types.get(&(owner, step.name))?)));
        if let Some((owner, written)) = field {
            return Some(self.swift_field(owner, written));
        }
        // `Rule.first` of `extension Rule { static let first = Rule(1) }`
        let constant = *self.swift_type_members(&types, step.name).first()?;
        self.swift_constant(constant)
    }

    /// What an alias of a standard type stands for: `UInt` of `typealias Word = UInt`.
    fn swift_aliased(&self, value: &Written) -> Option<Written> {
        let types = self.swift_written_types(value)?;
        let &[alias] = types.as_slice() else {
            return None;
        };
        let record = &self.symbols[alias as usize];
        if record.kind != SymKind::Alias || !self.swift_alias_targets(alias).is_empty() {
            return None;
        }
        let (_, written) = record.signature.split_once('=')?;
        let written = written.split(" where ").next()?.trim();
        (written != value.text && !written.ends_with('…')).then(|| Written {
            text: written.to_owned(),
            file: record.file,
            scope: (record.parent != NONE).then(|| record.parent - self.base[record.file as usize]),
        })
    }

    /// The type of a property that an extension adds to the type of a value.
    fn swift_property(
        &self,
        value: &Written,
        types: Option<&[u32]>,
        name: &str,
    ) -> Option<Written> {
        let properties = self.swift_properties.get_or_init(|| {
            let mut added: super::HashMap<_, Vec<_>> = super::HashMap::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) != Some(FileType::Swift) {
                    continue;
                }
                let bindings = self.facts(file).map_or(&[][..], |facts| &facts.bindings);
                for binding in bindings {
                    if let Some(path) = binding.name.strip_prefix(facts::SWIFT_PROPERTY)
                        && let Some((extended, name)) = path.rsplit_once('.')
                    {
                        let written = (file, extended, binding.type_name.as_str());
                        added.entry(name).or_default().push(written);
                    }
                }
            }
            added
        });
        let (text, _) = plain_type(&value.text);
        let mut fitting = properties.get(name)?.iter().filter(|(_, extended, _)| {
            types.map_or_else(
                || *extended == base(text) || protocols(text).contains(extended),
                |types| {
                    let owners = types.iter().flat_map(|&class| self.declaring_types(class));
                    owners
                        .into_iter()
                        .any(|owner| self.swift_named_by(owner, extended))
                },
            )
        });
        let &(file, _, written) = fitting.next()?;
        if fitting.any(|&(_, _, other)| other != written) {
            return None;
        }
        let written = written.strip_prefix(FULL_TYPE_PREFIX).unwrap_or(written);
        if plain_type(written).0 == "Self" {
            return Some(value.clone());
        }
        // `[Element]` of a list has the elements of that list.
        let mut words = written.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
        if words.any(|word| word == "Element") {
            let own = list_element(text)?;
            return Some(self.swift_text(&written.replace("Element", own), value));
        }
        Some(Written {
            text: written.to_owned(),
            file,
            scope: None,
        })
    }

    /// The types `name` that types declare themselves, that they inherit, or that the type of an
    /// alias has; the nearest one hides the others.
    pub(super) fn swift_nested(&self, outers: &[u32], name: &str) -> Ids {
        let Some(named) = self.types_by_name.get(name) else {
            return Ids::new();
        };
        outers
            .iter()
            .flat_map(|&outer| self.declaring_types(outer))
            .map(|outer| -> Ids {
                let inside = named.iter().copied().filter(|&symbol| {
                    let parent = self.symbols[symbol as usize].parent;
                    parent == outer || parent == NONE && self.swift_nested_in(symbol, &[outer])
                });
                inside.collect()
            })
            .find(|found| !found.is_empty())
            .unwrap_or_default()
    }

    /// What a `typealias` stands for: `Row` of `typealias Line = Row<Int>`, both protocols of
    /// `Row & Cell`; nothing for a list, tuple or function.
    pub(super) fn swift_alias_targets(&self, alias: u32) -> Ids {
        let record = &self.symbols[alias as usize];
        let Some((_, written)) = record.signature.split_once('=') else {
            return Ids::new();
        };
        let written = written.split(" where ").next().unwrap_or(written);
        let scope =
            (record.parent != NONE).then(|| record.parent - self.base[record.file as usize]);
        written
            .split('&')
            .map(|one| base(plain_type(one).0))
            .filter(|one| one.split('.').all(is_identifier))
            .filter_map(|one| self.resolve_type(record.file, None, scope, &one))
            .flat_map(|(types, _)| types)
            .filter(|&target| target != alias)
            .collect()
    }

    /// A type that is written with its module in front: a file of the module and the rest of the
    /// path. A type of that name hides the module.
    pub(super) fn swift_module_path<'t>(
        &self,
        file: u32,
        scope: Option<u32>,
        path: &'t str,
    ) -> Option<(u32, &'t str)> {
        let (module, rest) = path.split_once('.')?;
        let known = self.modules.get(&format!("swift:{module}"))?;
        let home = *self.modules.files_of(known).first()?;
        self.resolve_type(file, None, scope, module)
            .is_none()
            .then_some((home, rest))
    }

    /// Whether an extension of the project adds a member `name` to a list, range or other
    /// sequence of the standard library, which has no static members of its own; nothing for any
    /// other type.
    pub(super) fn swift_adds(&self, text: &str, name: &str) -> Option<bool> {
        let extended = protocols(text);
        if extended != LISTS {
            return None;
        }
        let own = base(text);
        let mut named = self.by_name.get(name).into_iter().flatten();
        Some(named.any(|&symbol| {
            let owner = self.owner_name(symbol);
            self.symbols[symbol as usize].parent == NONE
                && (*owner == *own || extended.contains(&&*owner))
        }))
    }

    /// The methods `name` of a value: those of its type in the project, or what extensions add to
    /// a type of the standard library.
    fn swift_methods(&self, value: &Written, name: &str) -> Ids {
        if let Some(real) = self.swift_aliased(value) {
            return self.swift_methods(&real, name);
        }
        let (text, _) = plain_type(&value.text);
        let mut found: Ids = match self.swift_written_types(value) {
            Some(types) => types
                .iter()
                .flat_map(|&class| self.members(class, name))
                .collect(),
            None => {
                let own = base(text);
                let protocols = protocols(text);
                let named = self.by_name.get(name).into_iter().flatten().copied();
                named
                    .filter(|&method| {
                        let symbol = &self.symbols[method as usize];
                        symbol.kind == SymKind::Method && symbol.parent == NONE && {
                            let owner = self.owner_name(method);
                            *owner == *own || protocols.contains(&&*owner)
                        }
                    })
                    .collect()
            }
        };
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The result that all of the methods share.
    fn swift_results(&self, methods: &[u32]) -> Option<Written> {
        let mut results = methods.iter().map(|&method| self.swift_result(method));
        let first = results.next()??;
        results
            .all(|result| result.is_some_and(|result| result.text == first.text))
            .then_some(first)
    }

    /// The written result of a function, the type itself for a type.
    pub(super) fn swift_result(&self, symbol: u32) -> Option<Written> {
        let record = self.symbols.get(symbol as usize)?;
        if record.kind.is_type() {
            return self.swift_named(symbol);
        }
        let written = result_text(&record.signature, &record.name)?;
        if written == "Self" && record.parent != NONE {
            return self.swift_named(record.parent);
        }
        Some(Written {
            text: written.to_owned(),
            file: record.file,
            scope: Some(symbol - self.base[record.file as usize]),
        })
    }

    /// `Rule` of `static let first = Rule(1)` and `static let first: Rule = make()`.
    fn swift_constant(&self, symbol: u32) -> Option<Written> {
        let record = &self.symbols[symbol as usize];
        if record.kind == SymKind::Const
            && record.parent != NONE
            && self.symbols[record.parent as usize].kind == SymKind::Enum
            && !record.signature.contains("static ")
        {
            return self.swift_named(record.parent);
        }
        let written = constant_type(&record.signature, &record.name)?;
        Some(Written {
            text: written.to_owned(),
            file: record.file,
            scope: (record.parent != NONE).then(|| record.parent - self.base[record.file as usize]),
        })
    }
}

/// `Row` of `Row<Cell>` and `Row.Type`, `Array` of `[Row]`.
fn base(text: &str) -> Cow<'_, str> {
    if text.starts_with('[') {
        return Cow::Borrowed(if element(text).is_some() {
            "Array"
        } else {
            "Dictionary"
        });
    }
    let name = text.strip_suffix(".Type").unwrap_or(text);
    // `Row<Int>.Cell` is no `Row`.
    if name.contains(">.") {
        return Cow::Owned(without_type_arguments(name));
    }
    Cow::Borrowed(name.split('<').next().unwrap_or(name))
}

/// What an index or `first` gives: `Row` of `[Row]`, `ArraySlice<Row>`, `Set<Row>` and
/// `[Key: Row]`.
fn list_element(text: &str) -> Option<&str> {
    element(text)
        .or_else(|| {
            let inner = text
                .strip_prefix("ArraySlice<")
                .or_else(|| text.strip_prefix("Set<"))?;
            inner.strip_suffix('>')
        })
        .or_else(|| {
            let inner = text.strip_prefix('[')?.strip_suffix(']')?;
            inner.split_once(':').map(|(_, value)| value)
        })
        .map(str::trim)
}

/// The type of a member that every list has.
fn list_member(item: &str, name: &str) -> Option<String> {
    Some(match name {
        "first" | "last" | "max" | "min" | "popLast" | "randomElement" | "removeFirst"
        | "remove" | "removeLast" => item.to_owned(),
        "count" | "endIndex" | "firstIndex" | "lastIndex" | "startIndex" => "Int".to_owned(),
        "dropFirst" | "dropLast" | "prefix" | "suffix" => format!("ArraySlice<{item}>"),
        "filter" | "reversed" | "shuffled" | "sorted" => format!("[{item}]"),
        _ => return None,
    })
}

/// The type of a member of a list or range whose elements nothing states.
fn sequence_member(text: &str, name: &str) -> Option<String> {
    let own = base(text);
    match name {
        "compactMap" | "flatMap" | "map" if protocols(text) == LISTS => Some("Array".to_owned()),
        "dropFirst" | "dropLast" | "prefix" | "suffix"
            if matches!(&*own, "ArraySlice" | "Range" | "Substring") =>
        {
            Some(text.to_owned())
        }
        _ => None,
    }
}

/// Protocols of a type of the standard library that a project extends for its values.
fn protocols(text: &str) -> &'static [&'static str] {
    match &*base(text) {
        "Array" | "ArraySlice" | "ClosedRange" | "CountableRange" | "Dictionary" | "Range"
        | "Set" => LISTS,
        "String" | "Substring" => TEXTS,
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt" | "UInt8" | "UInt16" | "UInt32"
        | "UInt64" => INTEGERS,
        "CGFloat" | "Double" | "Float" => &["BinaryFloatingPoint", "FloatingPoint", "Numeric"],
        _ => &[],
    }
}

/// `[Row]?` of `func load(_ from: Int) throws -> [Row]? where T: Row`.
pub(super) fn result_text<'t>(signature: &'t str, name: &str) -> Option<&'t str> {
    let open = opening(signature, name)?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    let (_, written) = signature[close + 1..].split_once("->")?;
    let written = written.split(" where ").next().unwrap_or(written).trim();
    (!written.is_empty() && !written.ends_with('…')).then_some(written)
}

/// The type that a constant states or creates.
fn constant_type<'t>(signature: &'t str, name: &str) -> Option<&'t str> {
    let rest = ["let ", "var "].iter().find_map(|word| {
        let (_, rest) = signature.split_once(word)?;
        let rest = rest.trim_start().trim_start_matches('`');
        Some(
            rest.strip_prefix(name)?
                .trim_start_matches('`')
                .trim_start(),
        )
    })?;
    if let Some(written) = rest.strip_prefix(':') {
        let written = written.split(['=', '{']).next().unwrap_or(written);
        return Some(written.trim());
    }
    let made = rest.strip_prefix('=')?.trim_start();
    let end = made.find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')))?;
    (made.starts_with(char::is_uppercase) && made[end..].starts_with(['(', '<']))
        .then_some(&made[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_state_results_and_constants() {
        for (signature, name, expected) in [
            (
                "func load(_ a: (Int) -> Row) throws -> [Row]?",
                "load",
                Some("[Row]?"),
            ),
            (
                "func `is`<T: Row>(_ row: T) -> T where T: Cell",
                "is",
                Some("T"),
            ),
            ("func stop()", "stop", None),
        ] {
            assert_eq!(result_text(signature, name), expected, "{signature}");
        }
        for (signature, expected) in [
            ("static let first = Rule(help: \"a\")", Some("Rule")),
            ("static let first: Rule = make()", Some("Rule")),
            ("static let first = Rule.other", None),
            ("static let first = make()", None),
        ] {
            assert_eq!(constant_type(signature, "first"), expected, "{signature}");
        }
    }

    #[test]
    fn lists_tell_their_elements() {
        for (text, expected) in [
            ("[Row]", Some("Row")),
            ("ArraySlice<Row>", Some("Row")),
            ("[String: Row]", Some("Row")),
            ("Row", None),
        ] {
            assert_eq!(list_element(text), expected, "{text}");
        }
    }
}
