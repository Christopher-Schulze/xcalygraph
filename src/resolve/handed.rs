//! The types of parameters without one, by what the calls hand over
//! (`SourceIdentityKind::HandedArguments`): with `build(Setting.new)`, `setting` of
//! `def build(setting)` can be a `Setting`. Each round follows the parameters one call further.

use super::python_types::{PythonHands, parameter_key};
use super::{Binding, FileMemory, Ids, Index, MAX_DISPATCH, NONE, SymKind, chains, facts, ruby};
use crate::domain::facts::SourceIdentityKind;
use crate::domain::filetype::FileType;
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::domain::role::Role;
use rayon::prelude::*;

/// Calls inside of calls that hand a parameter on.
const ROUNDS: usize = 5;

/// The types of a parameter by its function and its name.
pub(super) type Handed<'a> = HashMap<(u32, &'a str), Ids>;

pub(super) struct Call<'a> {
    pub(super) file: u32,
    pub(super) scope: Option<u32>,
    pub(super) receiver: &'a str,
    pub(super) name: &'a str,
    /// The arguments by their key.
    pub(super) arguments: Vec<(&'a str, &'a str)>,
}

/// The parameters of a function without a type, by their key and their name.
pub(super) type Takes<'a> = HashMap<u32, Vec<(&'a str, &'a str)>>;

impl<'a> Index<'a> {
    /// Reads the lines of all files and follows them until nothing new turns up.
    pub(super) fn link_handed(&mut self) {
        let input = self.input;
        let mut takes: Takes<'a> = HashMap::default();
        let mut calls: Vec<Call<'a>> = Vec::new();
        for (file, facts) in input.facts.iter().enumerate() {
            let lines = facts
                .as_ref()
                .and_then(|facts| facts.source_identity(SourceIdentityKind::HandedArguments, 0));
            for line in lines.unwrap_or_default().lines() {
                let mut parts = line.split('\t');
                let (Some(kind), Some(scope)) = (parts.next(), parts.next()) else {
                    continue;
                };
                let (Some(first), Some(name)) = (parts.next(), parts.next()) else {
                    continue;
                };
                let scope = scope.parse::<u32>().ok();
                if kind == "<" {
                    if let Some(scope) = scope {
                        let function = self.base[file] + scope;
                        takes.entry(function).or_default().push((first, name));
                    }
                } else {
                    calls.push(Call {
                        file: file as u32,
                        scope,
                        receiver: first,
                        name,
                        arguments: parts.filter_map(|part| part.split_once('=')).collect(),
                    });
                }
            }
        }
        if takes.is_empty() {
            return;
        }
        self.takes = takes;
        let (calls, python): (Vec<_>, Vec<_>) = calls
            .into_iter()
            .partition(|call| self.file_type(call.file) == Some(FileType::Ruby));
        self.link_python(python);
        self.link_ruby(calls);
    }

    fn link_python(&mut self, mut calls: Vec<Call<'a>>) {
        // A name that only functions without such a parameter have asks for nothing.
        calls.retain(|call| {
            let name = call.receiver.rsplit('.').next().unwrap_or_default();
            self.by_name.get(name).is_none_or(|named| {
                named.iter().any(|symbol| {
                    !self.symbols[*symbol as usize].kind.is_callable()
                        || self.takes.contains_key(symbol)
                })
            })
        });
        // The calls of one file share what its names mean.
        let files: Vec<&[Call<'a>]> = calls.chunk_by(|one, next| one.file == next.file).collect();
        let mut given: Vec<Vec<PythonHands<'a>>> = files
            .par_iter()
            .map(|calls| {
                let _memory = FileMemory::start();
                calls.iter().map(|call| self.python_hands(call)).collect()
            })
            .collect();
        for _ in 0..ROUNDS {
            let found = Self::python_joined(&given);
            if found == self.python_handed {
                break;
            }
            let before = std::mem::replace(&mut self.python_handed, found);
            let after = &self.python_handed;
            let changed: HashSet<u64> = before
                .keys()
                .chain(after.keys())
                .filter(|parameter| before.get(parameter) != after.get(parameter))
                .map(|&(function, name)| parameter_key(function, name))
                .collect();
            let index = &*self;
            let stale = |given: &PythonHands<'a>| given.1.iter().any(|key| changed.contains(key));
            given
                .par_iter_mut()
                .zip(&files)
                .filter(|(given, _)| given.iter().any(stale))
                .for_each(|(given, calls)| {
                    let _memory = FileMemory::start();
                    // Most calls hand over the same in every round.
                    for (given, call) in given.iter_mut().zip(*calls) {
                        if stale(given) {
                            *given = index.python_hands(call);
                        }
                    }
                });
        }
    }

    fn link_ruby(&mut self, mut calls: Vec<Call<'a>>) {
        let named: HashSet<&str> = self
            .takes
            .keys()
            .map(|&function| {
                let symbol = &self.symbols[function as usize];
                if symbol.kind.is_type() || *symbol.name == *"initialize" {
                    "new"
                } else {
                    symbol.name.as_str()
                }
            })
            .collect();
        calls.retain(|call| {
            named.contains(call.name) || call.name == "initialize" && named.contains("new")
        });
        for _ in 0..ROUNDS {
            let found = self.handed_round(&calls);
            if found == self.handed {
                break;
            }
            self.handed = found;
        }
        // A field that no call gives a type has none.
        let unknown: Vec<(u32, &'a str)> = self
            .field_types
            .iter()
            .filter(|(_, written)| written.starts_with(facts::HANDED_PREFIX))
            .filter(|&(&(class, _), written)| {
                let file = self.symbols[class as usize].file;
                self.handed_value(file, None, written).is_none()
            })
            .map(|(&field, _)| field)
            .collect();
        for field in unknown {
            self.field_types.remove(&field);
        }
    }

    fn handed_round(&self, calls: &[Call<'a>]) -> Handed<'a> {
        let given: Vec<((u32, &'a str), Ids)> = calls
            .par_iter()
            .flat_map_iter(|call| self.handed_by(call))
            .collect();
        let mut found: Handed<'a> = HashMap::default();
        for (parameter, types) in given {
            found.entry(parameter).or_default().extend(types);
        }
        for types in found.values_mut() {
            types.sort_unstable();
            types.dedup();
        }
        // An object of any class: naming all of them helps nobody.
        found.retain(|_, types| types.len() <= MAX_DISPATCH);
        found
    }

    /// The parameters that a call gives a type.
    fn handed_by(&self, call: &Call<'a>) -> Vec<((u32, &'a str), Ids)> {
        let mut found = Vec::new();
        let role = |file: u32| self.input.files[file as usize].role;
        for function in self.ruby_callees(call.file, call.scope, call.receiver, call.name) {
            let Some(parameters) = self.takes.get(&function) else {
                continue;
            };
            let owner = self.symbols[function as usize].file;
            for (key, name) in parameters {
                let given = call.arguments.iter().find(|(given, _)| given == key);
                let types =
                    given.and_then(|(_, value)| self.handed_value(call.file, call.scope, value));
                let Some(mut types) = types else { continue };
                // The program does not know what only its tests declare.
                if role(owner) != Role::Test {
                    types
                        .retain(|&mut class| role(self.symbols[class as usize].file) != Role::Test);
                }
                if !types.is_empty() {
                    found.push(((function, *name), types));
                }
            }
        }
        found
    }

    /// The types of a value of such a line.
    pub(super) fn handed_value(&self, file: u32, scope: Option<u32>, value: &str) -> Option<Ids> {
        // `@row = row.next` leads back to itself.
        let _guard = super::DepthGuard::enter()?;
        if let Some(parameter) = value.strip_prefix(facts::HANDED_PREFIX) {
            let (function, path) = parameter.split_once(':')?;
            let function = self.base[file as usize] + function.parse::<u32>().ok()?;
            let name = path.split('.').next()?;
            let types = self.handed.get(&(function, name))?.clone();
            return self.after(types, path);
        }
        if value == "self" || value.starts_with("self.") {
            let mut types = self.owner_type(file, scope)?;
            // In a module it is an object of a class that includes it.
            types.extend(self.ruby_including(&types));
            return self.after(types, value);
        }
        let symbols = &self.facts(file)?.symbols;
        let line = scope.and_then(|scope| symbols.get(scope as usize));
        let binding = Binding {
            scope,
            name: Name::default(),
            type_name: value.into(),
            line: line.map_or(u32::MAX, |symbol| symbol.end_line),
            visibility: None,
            value_byte: facts::NO_BYTE,
            declared: false,
        };
        let imports = self.file_imports.get(file as usize)?;
        self.binding_type(file, imports, scope, &binding)
            .map(|(types, _)| types)
    }

    /// The types behind the first step of `path`, which has `types`.
    fn after(&self, types: Ids, path: &str) -> Option<Ids> {
        if !path.contains('.') {
            return Some(types);
        }
        let steps = chains::receiver_steps(path)?;
        steps
            .iter()
            .skip(1)
            .try_fold(types, |types, step| self.advance_chain(&types, *step))
            .ok()
    }

    /// Whether what a method gives back starts with a parameter that gets several classes: which of
    /// them one call gives back is open.
    pub(super) fn returns_any_argument(&self, file: u32, method: u32, result: &str) -> bool {
        const MOST_LOCALS: usize = 4;
        let function = self.base[file as usize] + method;
        let mut path = result;
        for _ in 0..MOST_LOCALS {
            let whole = path.strip_prefix(facts::TYPEOF_PREFIX).unwrap_or(path);
            let head = whole.split(['.', '(']).next().unwrap_or_default();
            if whole[head.len()..].starts_with('(') {
                return false;
            }
            if let Some(types) = self.handed.get(&(function, head)) {
                return self.ruby_kinds(types) > 1;
            }
            let Some(binding) = self.binding(file, Some(method), head, u32::MAX, facts::NO_BYTE)
            else {
                return false;
            };
            path = binding.type_name.as_str();
        }
        false
    }

    /// What the calls hand over as the parameter `name` of the function around a place, unless
    /// something else binds the name there.
    pub(super) fn handed_name(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
        bound: Option<&Binding>,
    ) -> Option<Ids> {
        if self.handed.is_empty()
            || bound.is_some_and(|bound| {
                bound.type_name.as_str() != facts::HIDING_BINDING || bound.visibility.is_some()
            })
        {
            return None;
        }
        let mut around = self.base[file as usize] + scope?;
        while around != NONE {
            let symbol = &self.symbols[around as usize];
            if symbol.kind.is_callable() {
                return self.handed.get(&(around, name)).cloned();
            }
            if symbol.kind.is_type() || symbol.kind == SymKind::Op {
                return None;
            }
            around = symbol.parent;
        }
        None
    }

    /// The methods that a call can run, by what the source says about its receiver alone.
    fn ruby_callees(&self, file: u32, scope: Option<u32>, receiver: &str, name: &str) -> Ids {
        if self.file_type(file) != Some(FileType::Ruby) {
            return Ids::new();
        }
        let taker = if name == "new" { "initialize" } else { name };
        let mut found = match receiver {
            "" => {
                let around = self.owner_type(file, scope).unwrap_or_default();
                let own = self.ruby_type_members(&around, taker);
                if own.is_empty() && taker == name {
                    self.ruby_only(file, name)
                } else {
                    own
                }
            }
            "super" => {
                let around = self.owner_type(file, scope).unwrap_or_default();
                let above: Ids = around
                    .iter()
                    .flat_map(|class| self.supertypes.get(class).into_iter().flatten())
                    .copied()
                    .collect();
                let found = self.ruby_type_members(&above, name);
                // `initialize` of `Data.define(:row)`
                if found.is_empty() && name == "initialize" {
                    around
                } else {
                    found
                }
            }
            _ => {
                let types = self.handed_value(file, scope, receiver).unwrap_or_default();
                // `project.new(Target)` with `def new(type)` makes no project.
                let own = types.iter().any(|&class| !self.makes_objects(class));
                let taker = if own { name } else { taker };
                let found = self.ruby_handed(&types, taker).0;
                // The fields of `Struct.new(:row)` are what a new object gets.
                if found.is_empty() && taker == "initialize" {
                    types
                } else {
                    found
                }
            }
        };
        let constant = receiver
            .strip_prefix(facts::TYPEOF_PREFIX)
            .is_some_and(|path| {
                path.starts_with(|ch: char| ch.is_ascii_uppercase()) && !path.contains('.')
            });
        let on_class =
            |method: u32| ruby::is_class_method(&self.symbols[method as usize].signature);
        if taker == name && found.iter().any(|&method| on_class(method) == constant) {
            found.retain(|&mut method| on_class(method) == constant);
        }
        if found.len() > MAX_DISPATCH {
            found.clear();
        }
        found
    }
}
