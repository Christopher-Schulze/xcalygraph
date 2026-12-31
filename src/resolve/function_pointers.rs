//! Calls through function pointers of the C family: `ops->open(path)` reaches what the
//! initializers and assignments of the project store in the member `open` of that type
//! (`src/extract/function_pointers.rs`). Every such edge is inferred: which of them runs is
//! decided at run time.

use super::cfamily::is_cfamily;
use super::{Confidence, HashMap, Ids, Imports, Index, Outcome, Receiver, Ref};
use crate::domain::c_parameters;
use crate::domain::facts::{SourceIdentityKind, SymKind};
use crate::domain::name::Name;

/// More functions than this in one member say nothing about a single call.
const MOST_TARGETS: usize = 24;

/// Scope of a pointer outside every function.
const FILE_LEVEL: u32 = u32::MAX;

/// Forwarding is followed over this many functions.
const MOST_FORWARDS: usize = 8;

/// One pointer.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    /// Type symbol and member.
    Member(u32, Name),
    /// Variable symbol and member, which is empty for a plain pointer.
    Variable(u32, Name),
    /// File, enclosing function and name of a pointer without a symbol.
    Local(u32, u32, Name),
    /// Function and position of its parameter.
    Argument(u32, u32),
}

/// Functions by the pointer that holds them.
pub type FunctionPointers = HashMap<Slot, Ids>;

impl Index<'_> {
    pub(super) fn function_pointers(&self) -> FunctionPointers {
        let mut found = FunctionPointers::default();
        let lines = |file: u32| {
            self.surface(file)
                .filter(|_| is_cfamily(self.file_type(file)))
                .and_then(|it| it.source_identity(SourceIdentityKind::FunctionPointers, 0))
                .unwrap_or_default()
                .lines()
                .map(|line| -> Vec<&str> { line.split('\t').collect() })
        };
        let files = 0..self.input.files.len() as u32;
        // Order of the members of a type, for `{ f, g }`.
        let mut orders: HashMap<u32, Vec<&str>> = HashMap::default();
        // The same for `struct { .. } table[]`, whose type has no name.
        let mut unnamed: HashMap<(u32, &str), Vec<&str>> = HashMap::default();
        for file in files.clone() {
            for line in lines(file) {
                let ["O", _, owner, _, members] = line.as_slice() else {
                    continue;
                };
                let members = members.split(',').collect();
                if let Some(variable) = owner.strip_prefix('=') {
                    unnamed.insert((file, variable), members);
                } else if let Some(owner) = self.pointed_type(file, owner) {
                    orders.insert(owner, members);
                }
            }
        }
        // Pointers that receive what the callers of a function pass.
        let mut forwards: Vec<(Slot, Slot)> = Vec::new();
        for file in files {
            for line in lines(file) {
                let [kind, scope, owner, member, function] = line.as_slice() else {
                    continue;
                };
                let scope: Option<u32> = scope.parse().ok();
                let slot = match *kind {
                    "T" => self.pointed_type(file, owner).and_then(|owner| {
                        let member = match member.strip_prefix('#') {
                            Some(position) => nth_member(&orders, owner, position)?,
                            None => Name::new(member),
                        };
                        Some(Slot::Member(owner, member))
                    }),
                    "A" => self
                        .pointed_function(file, owner)
                        .and_then(|callee| Some(Slot::Argument(callee, member.parse().ok()?))),
                    "V" | "L" => {
                        // `command#1`: the second member of the type of the variable.
                        let member = match member.split_once('#') {
                            Some(("", position)) => unnamed
                                .get(&(file, *owner))
                                .and_then(|order| nth(order, position)),
                            Some((declared, position)) => self
                                .pointed_type(file, declared)
                                .and_then(|declared| nth_member(&orders, declared, position)),
                            None => Some(Name::new(member)),
                        };
                        let variable = (*kind == "V")
                            .then(|| self.pointed_variable(file, owner))
                            .flatten();
                        let place = scope.filter(|_| *kind == "L").unwrap_or(FILE_LEVEL);
                        member.map(|member| match variable {
                            Some(variable) => Slot::Variable(variable, member),
                            None => Slot::Local(file, place, local_name(owner, &member)),
                        })
                    }
                    _ => None,
                };
                let Some(slot) = slot else { continue };
                if let Some(position) = function.strip_prefix('@') {
                    if let (Some(scope), Ok(position)) = (scope, position.parse()) {
                        let id = self.base[file as usize] + scope;
                        let from = self.definition_of(id).unwrap_or(id);
                        forwards.push((slot, Slot::Argument(from, position)));
                    }
                } else if let Some(function) = self.pointed_function(file, function) {
                    let held = found.entry(slot).or_default();
                    if !held.contains(&function) {
                        held.push(function);
                    }
                }
            }
        }
        for _ in 0..MOST_FORWARDS {
            let mut changed = false;
            for (to, from) in &forwards {
                let Some(passed) = found.get(from).cloned() else {
                    continue;
                };
                let held = found.entry(*to).or_default();
                for function in passed {
                    if !held.contains(&function) {
                        held.push(function);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        for held in found.values_mut() {
            held.sort_unstable();
        }
        found
    }

    /// The functions a call through a pointer can reach.
    pub(super) fn pointed_calls(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Outcome> {
        if !is_cfamily(self.file_type(file)) {
            return None;
        }
        let known = &self.function_pointers;
        let name = reference.name;
        let found = match reference.qualifier.as_deref() {
            None => reference
                .scope
                .and_then(|scope| {
                    known
                        .get(&Slot::Local(file, scope, name))
                        .or_else(|| self.pointed_parameter(file, scope, &name))
                })
                .or_else(|| {
                    let variable = self.pointed_variable(file, &name)?;
                    known.get(&Slot::Variable(variable, Name::new("")))
                })
                .or_else(|| known.get(&Slot::Local(file, FILE_LEVEL, name))),
            Some(qualifier) => {
                let receiver = without_brackets(qualifier);
                let chain: Vec<&str> = receiver.split('.').map(str::trim).collect();
                let variable = match chain.as_slice() {
                    [variable] => self.pointed_variable(file, variable),
                    _ => None,
                };
                // `local.open(..)`, then a variable of the file with or without a symbol.
                let local = |scope| {
                    let [variable] = chain.as_slice() else {
                        return None;
                    };
                    known.get(&Slot::Local(file, scope, local_name(variable, &name)))
                };
                reference
                    .scope
                    .and_then(local)
                    .or_else(|| {
                        variable.and_then(|variable| known.get(&Slot::Variable(variable, name)))
                    })
                    .or_else(|| local(FILE_LEVEL))
                    .or_else(|| {
                        let Receiver::Known(types, _) =
                            self.receiver_type(file, imports, reference, &chain)
                        else {
                            return None;
                        };
                        types.iter().find_map(|&owner| {
                            let owner = self.type_behind(owner);
                            known.get(&Slot::Member(owner, name))
                        })
                    })
            }
        }?;
        (!found.is_empty() && found.len() <= MOST_TARGETS).then(|| {
            let targets = found.iter().map(|&it| (it, Confidence::Inferred)).collect();
            Outcome::Targets(targets, Confidence::Inferred)
        })
    }

    fn named<'n>(
        &'n self,
        name: &str,
        wanted: fn(SymKind) -> bool,
    ) -> impl Iterator<Item = u32> + 'n {
        let named = self.by_name.get(name).into_iter().flatten().copied();
        named.filter(move |&id| {
            let symbol = &self.symbols[id as usize];
            wanted(symbol.kind) && is_cfamily(self.file_type(symbol.file))
        })
    }

    fn is_static(&self, id: u32) -> bool {
        let signature = &self.symbols[id as usize].signature;
        signature.split_whitespace().any(|word| word == "static")
    }

    /// The type a declaration names, behind its typedefs.
    fn pointed_type(&self, file: u32, declared: &str) -> Option<u32> {
        let name = declared
            .split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == ':'))
            .rfind(|word| !matches!(*word, "" | "const" | "volatile" | "struct" | "union"))?;
        let (types, _) = self.resolve_type(file, None, None, name)?;
        types.first().map(|&found| self.type_behind(found))
    }

    /// `struct file_ops` for `typedef struct file_ops FileOps`.
    fn type_behind(&self, id: u32) -> u32 {
        let symbol = &self.symbols[id as usize];
        let tag = (symbol.kind == SymKind::Alias)
            .then(|| {
                let words = symbol
                    .signature
                    .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
                let mut words = words.skip_while(|word| !matches!(*word, "struct" | "union"));
                words.nth(1)
            })
            .flatten();
        let Some(tag) = tag else { return id };
        let tagged = self.named(tag, |kind| kind == SymKind::Struct);
        tagged
            .min_by_key(|&other| (self.symbols[other as usize].file != symbol.file, other))
            .unwrap_or(id)
    }

    /// The function a file means by a name: its own, else the only one that others can see.
    fn pointed_function(&self, file: u32, name: &str) -> Option<u32> {
        let definition = |id: u32| self.definition_of(id).unwrap_or(id);
        let mut own = self.by_name.get(name)?.iter().copied();
        let own = own.find(|&id| {
            let symbol = &self.symbols[id as usize];
            symbol.file == file && symbol.kind.is_callable()
        });
        if let Some(own) = own {
            return Some(definition(own));
        }
        let mut only = None;
        for id in self.named(name, SymKind::is_callable) {
            let id = definition(id);
            if self.is_static(id) || only == Some(id) {
                continue;
            }
            // Two of them already say nothing: names like `Run` have thousands.
            if only.is_some() {
                return None;
            }
            only = Some(id);
        }
        only
    }

    /// One symbol for a variable and its `extern` declarations.
    fn pointed_variable(&self, file: u32, name: &str) -> Option<u32> {
        let is_variable = |kind| matches!(kind, SymKind::Var | SymKind::Const);
        let mut shared = None;
        for id in self.named(name, is_variable) {
            if self.is_static(id) {
                if self.symbols[id as usize].file == file {
                    return Some(id);
                }
            } else if shared.is_none_or(|first| id < first) {
                shared = Some(id);
            }
        }
        shared
    }

    /// What callers pass for the parameter `name` of a function.
    fn pointed_parameter(&self, file: u32, scope: u32, name: &str) -> Option<&Ids> {
        let id = self.base[file as usize] + scope;
        let signature = &self.symbols[id as usize].signature;
        let position = c_parameters::position(signature, name)?.position;
        let function = self.definition_of(id).unwrap_or(id);
        self.function_pointers
            .get(&Slot::Argument(function, position))
    }
}

/// `disk.open` for a member of a variable without a symbol, `hook` for a plain pointer.
fn local_name(variable: &str, member: &str) -> Name {
    if member.is_empty() {
        Name::new(variable)
    } else {
        Name::new(&format!("{variable}.{member}"))
    }
}

fn nth_member(orders: &HashMap<u32, Vec<&str>>, owner: u32, position: &str) -> Option<Name> {
    nth(orders.get(&owner)?, position)
}

fn nth(order: &[&str], position: &str) -> Option<Name> {
    let member = order.get(position.parse::<usize>().ok()?)?;
    (!member.is_empty()).then(|| Name::new(member))
}

/// `commands.run` for `commands[i].run`, `ops` for `(*ops)`.
fn without_brackets(expression: &str) -> String {
    let mut depth = 0_usize;
    let mut kept = String::new();
    for ch in expression.chars() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            '(' | ')' | '*' | '&' | ' ' if depth == 0 => {}
            _ if depth == 0 => kept.push(ch),
            _ => {}
        }
    }
    kept
}
