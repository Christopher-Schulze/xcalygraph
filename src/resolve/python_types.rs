//! Types of Python expressions (`domain::python_values`): what a receiver is, through
//! annotations with arguments, containers, assignments, results and attributes. Everything found
//! here is inferred.

use super::handed::Call;
use super::*;
use crate::domain::python_values::{Locals, Seen, Statement, split};
use std::sync::OnceLock;

/// Nested values that one receiver is followed through.
const MAX_DEPTH: u32 = 24;
/// Steps that are left for the classes of a check.
const CHECK_STEPS: u32 = 32;
/// Steps that are left for the members of a value that was found.
const MEMBER_STEPS: u32 = 128;
/// Values that one receiver may read in total.
const MAX_STEPS: u32 = 600;
/// The same for who is called and what a call hands over: these are short ways, asked often.
const LINK_STEPS: u32 = 40;
/// Alternatives that still name a receiver.
const MAX_ALTERNATIVES: usize = 8;
/// Classes above one class; a base named by several of them counts each time.
const MAX_BASES: usize = 64;

/// What one file states, by symbol and name.
#[derive(Default)]
pub(super) struct PythonFile<'a> {
    results: HashMap<u32, &'a str>,
    getters: HashSet<u32>,
    decorators: HashMap<u32, Vec<&'a str>>,
    /// Fixtures by name with whether they yield their value.
    fixtures: HashMap<&'a str, Vec<(u32, bool)>>,
    parameters: HashMap<u32, Vec<&'a str>>,
    bases: HashMap<u32, Vec<&'a str>>,
    fields: HashMap<(u32, &'a str), Held<'a>>,
    variables: HashMap<&'a str, Held<'a>>,
    locals: Locals<'a>,
    /// The names of `__all__` where the source lists them.
    all: Option<HashSet<&'a str>>,
    /// The names of the declared fields of a class in the order of the source.
    order: HashMap<u32, Vec<&'a str>>,
}

/// The values of a field or variable.
#[derive(Default)]
struct Held<'a> {
    declared: Option<&'a str>,
    values: Vec<&'a str>,
}

impl<'a> Held<'a> {
    fn add(&mut self, value: &'a str, declared: bool) {
        if declared {
            self.declared.get_or_insert(value);
        } else if self.values.len() < MAX_ALTERNATIVES {
            self.values.push(value);
        }
    }
}

impl<'a> PythonFile<'a> {
    fn read(surface: Option<&Surface<'a>>) -> Self {
        let mut file = Self::default();
        let text = |kind| {
            surface
                .and_then(|surface| {
                    let identities = surface.source_identities?;
                    let at = identities
                        .binary_search_by_key(&(kind, 0), |item| (item.kind, item.index))
                        .ok()?;
                    Some(identities[at].identity.as_str())
                })
                .unwrap_or_default()
        };
        for statement in text(SourceIdentityKind::PythonTypes)
            .lines()
            .filter_map(Statement::read)
        {
            match statement {
                // The last definition of a name with several is the one that counts.
                Statement::Result(symbol, value) => {
                    file.results.insert(symbol, value);
                }
                Statement::Getter(symbol) => {
                    file.getters.insert(symbol);
                }
                Statement::Decorator(symbol, value) => {
                    file.decorators.entry(symbol).or_default().push(value);
                }
                Statement::Fixture(symbol, name, yields) => {
                    file.fixtures
                        .entry(name)
                        .or_default()
                        .push((symbol, yields));
                }
                Statement::Parameter(symbol, value) => {
                    file.parameters.entry(symbol).or_default().push(value);
                }
                Statement::Base(symbol, value) => {
                    file.bases.entry(symbol).or_default().push(value);
                }
                Statement::Field(symbol, name, value, declared) => {
                    let order = file.order.entry(symbol).or_default();
                    if declared && !order.contains(&name) {
                        order.push(name);
                    }
                    file.fields
                        .entry((symbol, name))
                        .or_default()
                        .add(value, declared);
                }
                Statement::Variable(name, value, declared) => {
                    file.variables.entry(name).or_default().add(value, declared)
                }
                Statement::Exports(names) => {
                    file.all = Some(names.split(',').filter(|name| !name.is_empty()).collect());
                }
            }
        }
        file.locals = Locals::read(text(SourceIdentityKind::PythonLocals));
        file
    }
}

/// Standard types whose values lead on to other types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standard {
    /// A sequence, set, iterator or generator of its first argument.
    Items,
    Mapping,
    Tuple,
    /// A tuple of any length.
    Tuples,
    Awaitable,
    Manager,
    /// The last argument is the result.
    Callable,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Atom {
    Instance(u32, Vec<Type>),
    Class(u32, Vec<Type>),
    /// A function with the receiver it is bound to.
    Function(u32, Option<Box<Atom>>),
    Module(u32),
    Standard(Standard, Vec<Type>),
    StandardClass(Standard, Vec<Type>),
    /// A method of a standard type.
    Method(Box<Atom>, Known),
    /// A standard function whose result follows from its arguments.
    Known(Known),
    /// `super()` in a method of the class with this receiver.
    Super(u32, Box<Atom>),
    None,
    /// Outside of the root.
    External,
    /// Of Python and its library: never a class of the root.
    Library,
    Unknown,
}

/// Standard functions and methods that the evaluation follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Known {
    Awaited,
    Cast,
    Entries,
    Enumerate,
    Filter,
    First,
    Item,
    Iterate,
    Keys,
    Largest,
    Map,
    Same,
    Super,
    Type,
    Values,
    Zip,
    /// `reduce(add, rows)`: an item of the second argument.
    Second,
    /// `chain.from_iterable(lists)`.
    Flatten,
    /// `groupby(rows, key)`.
    Group,
    /// `cache(load)`, `lru_cache()(load)`: the function itself.
    Memo,
    /// `closing(row)`.
    Manager,
    /// `pool.submit(load, path)`, `to_thread(load, path)`.
    Started,
}

pub(super) type Type = Vec<Atom>;
/// What the calls hand over as parameters without an annotation, by function and name.
pub(super) type PythonHanded<'a> = HashMap<(u32, &'a str), Type>;
/// What one call hands over, and the parameters that this depends on by [`parameter_key`].
pub(super) type PythonHands<'a> = (Vec<((u32, &'a str), Type)>, Vec<u64>);
/// Classes with their arguments in the order of lookup.
type Order = smallvec::SmallVec<[(u32, Vec<Type>); 4]>;

fn unknown() -> Type {
    vec![Atom::Unknown]
}

fn add(all: &mut Type, more: Type) {
    for atom in more {
        if all.len() < MAX_ALTERNATIVES && !all.contains(&atom) {
            all.push(atom);
        }
    }
}

fn is_outside(atom: &Atom) -> bool {
    matches!(atom, Atom::External | Atom::Library)
}

/// Whether evaluation knows every alternative.
fn is_known(value: &Type) -> bool {
    !value.is_empty() && !value.contains(&Atom::Unknown)
}

/// Standard types by the last part of their name.
fn standard_type(name: &str) -> Option<Standard> {
    Some(match name {
        "list" | "List" | "set" | "Set" | "frozenset" | "FrozenSet" | "deque" | "Deque"
        | "Sequence" | "MutableSequence" | "Collection" | "Container" | "Iterable" | "Iterator"
        | "Generator" | "AsyncIterable" | "AsyncIterator" | "AsyncGenerator" | "AbstractSet"
        | "MutableSet" | "KeysView" | "ValuesView" | "Reversible" | "WeakSet" | "ContextVar" => {
            Standard::Items
        }
        "dict"
        | "Dict"
        | "Mapping"
        | "MutableMapping"
        | "defaultdict"
        | "DefaultDict"
        | "OrderedDict"
        | "ChainMap"
        | "Counter"
        | "WeakKeyDictionary"
        | "WeakValueDictionary" => Standard::Mapping,
        "tuple" | "Tuple" => Standard::Tuple,
        "Awaitable" | "Coroutine" | "Future" | "Task" | "Deferred" => Standard::Awaitable,
        "ContextManager"
        | "AsyncContextManager"
        | "AbstractContextManager"
        | "AbstractAsyncContextManager" => Standard::Manager,
        "Callable" => Standard::Callable,
        _ => return None,
    })
}

/// Standard functions by name: builtins and what is imported from outside of the root.
fn known_function(name: &str) -> Option<Known> {
    Some(match name {
        "next" | "anext" | "choice" => Known::First,
        "max" | "min" => Known::Largest,
        "iter" | "aiter" | "reversed" | "chain" | "sorted" => Known::Iterate,
        "enumerate" => Known::Enumerate,
        "zip" | "zip_longest" => Known::Zip,
        "filter" => Known::Filter,
        "map" => Known::Map,
        "cast" => Known::Cast,
        "copy" | "deepcopy" | "partial" | "replace" | "create_task" | "ensure_future"
        | "shield" | "wait_for" => Known::Same,
        "reduce" => Known::Second,
        "from_iterable" => Known::Flatten,
        "lru_cache" | "cache" | "wraps" => Known::Memo,
        // `object.__new__(Row)`
        "__new__" => Known::Cast,
        "groupby" => Known::Group,
        "closing" | "aclosing" => Known::Manager,
        "submit" | "to_thread" => Known::Started,
        "type" => Known::Type,
        "super" => Known::Super,
        "run" => Known::Awaited,
        _ => return None,
    })
}

/// Where the names of an expression are read.
#[derive(Clone)]
struct Place<'p> {
    file: u32,
    scope: Option<u32>,
    /// Byte inside the function; `None` for a value in names of the module.
    byte: Option<u32>,
    receiver: Option<&'p Atom>,
    /// Type parameters with their values.
    types: &'p [(String, Type)],
    /// The function whose result is read, and the arguments of the call.
    called: Option<(u32, &'p [Type])>,
    depth: u32,
}

impl Place<'_> {
    /// Where the values of names of the module are read.
    fn of_module(file: u32, depth: u32) -> Self {
        Self {
            file,
            scope: None,
            byte: None,
            receiver: None,
            types: &[],
            called: None,
            depth,
        }
    }
}

/// File, scope, byte and address of an expression that stands in the facts.
type Asked = (u32, Option<u32>, Option<u32>, usize, Option<(u32, bool)>);

thread_local! {
    /// Values that hold without type arguments, for the file in work.
    static VALUES: std::cell::RefCell<known::Known<Asked, Type>> = std::cell::RefCell::default();
    /// Those that depend on what calls hand over.
    static HANDED_VALUES: std::cell::RefCell<HashMap<Asked, Vec<u64>>> =
        std::cell::RefCell::default();
}

/// A parameter of a function as one number; two that share it are only read once more.
pub(super) fn parameter_key(function: u32, name: &str) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault};
    let hasher = BuildHasherDefault::<crate::domain::hash::FxHasher>::default();
    hasher.hash_one((function, name))
}

/// Forgets what the file asked.
pub(super) fn forget() {
    known::clear(&VALUES);
    HANDED_VALUES.with_borrow_mut(HashMap::clear);
}

/// Reads one expression.
struct Cursor<'t> {
    text: &'t str,
    at: usize,
}

impl<'t> Cursor<'t> {
    fn new(text: &'t str) -> Self {
        Self { text, at: 0 }
    }

    fn peek(&self) -> u8 {
        self.text.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == byte;
        self.at += usize::from(found);
        found
    }

    fn word(&mut self) -> &'t str {
        let rest = &self.text[self.at..];
        let end = rest
            .find(|ch: char| !ch.is_alphanumeric() && ch != '_')
            .unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    /// The text up to the bracket that closes the one before the cursor, which is passed.
    fn bracket(&mut self, open: u8, close: u8) -> &'t str {
        let rest = &self.text[self.at..];
        let mut depth = 1_u32;
        let end = rest
            .bytes()
            .position(|byte| {
                depth += u32::from(byte == open);
                depth -= u32::from(byte == close);
                depth == 0
            })
            .unwrap_or(rest.len());
        self.at = (self.at + end + 1).min(self.text.len());
        &rest[..end]
    }
}

/// Removes every class that stands again further behind: a shared base follows all its subclasses.
fn keep_last<T, A: smallvec::Array<Item = T>>(
    order: &mut smallvec::SmallVec<A>,
    class: impl Fn(&T) -> u32,
) {
    let mut index = 0;
    while index < order.len() {
        let current = class(&order[index]);
        if order[index + 1..].iter().any(|item| class(item) == current) {
            order.remove(index);
        } else {
            index += 1;
        }
    }
}

struct Evaluator<'i, 'a> {
    index: &'i Index<'a>,
    steps: std::cell::Cell<u32>,
    /// The parameters that the value depends on, by [`parameter_key`].
    asked: std::cell::RefCell<Vec<u64>>,
}

impl<'a> Index<'a> {
    pub(super) fn python_files(count: usize) -> Vec<OnceLock<PythonFile<'a>>> {
        std::iter::repeat_with(OnceLock::new).take(count).collect()
    }

    /// Whether a function around `reference` binds its name.
    pub(super) fn python_binds(&self, file: u32, reference: &Ref) -> bool {
        let locals = &self.python_file(file).locals;
        let base = self.base[file as usize];
        let mut scope = reference.scope;
        while let Some(index) = scope {
            if locals.binds(scope, &reference.name) {
                return true;
            }
            let parent = self.symbols[(base + index) as usize].parent;
            scope = (parent != NONE).then(|| parent - base);
        }
        false
    }

    pub(super) fn python_assigns(&self, module: u32, name: &str) -> bool {
        let files = self.modules.files_of(module);
        files
            .iter()
            .any(|&file| self.python_file(file).variables.contains_key(name))
    }

    /// Whether the module assigns `name` something other than `None`: `load = other` puts that in
    /// the place of every definition.
    pub(super) fn python_reassigns(&self, module: u32, name: &str) -> bool {
        self.modules.files_of(module).iter().any(|&file| {
            let held = self.python_file(file).variables.get(name);
            held.is_some_and(|held| held.values.iter().any(|value| *value != "None"))
        })
    }

    pub(super) fn python_all(&self, file: u32) -> Option<&HashSet<&'a str>> {
        self.python_file(file).all.as_ref()
    }

    fn python_file(&self, file: u32) -> &PythonFile<'a> {
        self.python_files[file as usize].get_or_init(|| PythonFile::read(self.surface(file)))
    }

    /// The class and its bases in the order in which Python looks for a member.
    fn python_order(&self, class: u32) -> Ids {
        let mut order = Ids::new();
        let mut pending: Ids = smallvec::smallvec![class];
        while let Some(current) = pending.pop() {
            if order.len() >= MAX_BASES {
                break;
            }
            order.push(current);
            let bases = self.supertypes.get(&current).into_iter().flatten();
            pending.extend(bases.rev().copied().filter(|base| *base != current));
        }
        keep_last(&mut order, |id| *id);
        order
    }

    /// The nearest definition of `name` behind the class itself.
    pub(super) fn python_inherited(&self, class: u32, name: &str) -> Ids {
        self.python_order(class)
            .into_iter()
            .skip(1)
            .map(|base| self.members_direct(base, name))
            .find(|found| !found.is_empty())
            .unwrap_or_default()
    }

    fn python_class_around(&self, file: u32, scope: Option<u32>) -> Option<u32> {
        let mut current = self.base[file as usize] + scope?;
        loop {
            let symbol = &self.symbols[current as usize];
            if symbol.kind.is_type() {
                return Some(current);
            }
            current = Some(symbol.parent).filter(|&parent| parent != NONE)?;
        }
    }

    /// The pytest fixture that `name` means in a function and whether it yields: one of the class,
    /// then of the file, then of the nearest `conftest.py`. A fixture that takes one of its own
    /// name means the next one.
    pub(super) fn python_fixture(
        &self,
        name: &str,
        file: u32,
        scope: Option<u32>,
    ) -> Option<(u32, bool)> {
        let found = |other: u32, class: Option<u32>| {
            let named = self.python_file(other).fixtures.get(name)?;
            let base = self.base[other as usize];
            named.iter().rev().copied().find_map(|(local, yields)| {
                let parent = self.symbols[(base + local) as usize].parent;
                let own = other == file && Some(local) == scope;
                (!own && parent == class.unwrap_or(NONE)).then_some((base + local, yields))
            })
        };
        let of_class = || {
            self.python_order(self.python_class_around(file, scope)?)
                .into_iter()
                .find_map(|class| found(self.symbols[class as usize].file, Some(class)))
        };
        let of_directory = || {
            let mut package = self.modules.modules[self.module_of(file) as usize]
                .name
                .as_str();
            loop {
                package = package.rsplit_once('.').map_or("", |(outer, _)| outer);
                let name = if package.is_empty() {
                    "conftest".to_owned()
                } else {
                    format!("{package}.conftest")
                };
                let module = self.python_module(&name);
                let files = module.map(|module| self.modules.files_of(module));
                let known = files
                    .into_iter()
                    .flatten()
                    .filter(|&&other| other != file)
                    .find_map(|&other| found(other, None));
                if known.is_some() || package.is_empty() {
                    return known;
                }
            }
        };
        of_class()
            .or_else(|| found(file, None))
            .or_else(of_directory)
    }

    /// The parameters that a call hands a value, and whether that depends on other calls.
    pub(super) fn python_hands(&self, call: &Call<'a>) -> PythonHands<'a> {
        let evaluator = Evaluator {
            index: self,
            steps: std::cell::Cell::new(LINK_STEPS),
            asked: std::cell::RefCell::default(),
        };
        let place = Place {
            file: call.file,
            scope: call.scope,
            byte: None,
            receiver: None,
            types: &[],
            called: None,
            depth: 0,
        };
        let callee = evaluator.value(call.receiver, &place);
        let mut found = Vec::new();
        for atom in &callee {
            let function = match atom {
                Atom::Function(id, receiver) => {
                    let parent = self.symbols[*id as usize].parent;
                    let method = parent != NONE && self.symbols[parent as usize].kind.is_type();
                    // `Shop.sell(shop, row)`: the first argument is the object.
                    (!method || receiver.is_some()).then_some(*id)
                }
                Atom::Class(..) => match evaluator.member(atom, "__init__", &place, 0).as_deref() {
                    Some([Atom::Function(id, _)]) => Some(*id),
                    _ => None,
                },
                Atom::Instance(..) => {
                    match evaluator.member(atom, "__call__", &place, 0).as_deref() {
                        Some([Atom::Function(id, _)]) => Some(*id),
                        _ => None,
                    }
                }
                _ => None,
            };
            let Some((function, parameters)) =
                function.and_then(|function| Some((function, self.takes.get(&function)?)))
            else {
                continue;
            };
            let role = |id: u32| self.input.files[self.symbols[id as usize].file as usize].role;
            for (key, name) in parameters {
                let given = call.arguments.iter().find(|(given, _)| given == key);
                let Some((_, value)) = given else { continue };
                evaluator.steps.set(LINK_STEPS);
                let mut value = evaluator.value(value, &place);
                value.retain(|atom| match atom {
                    Atom::Unknown | Atom::External | Atom::Library | Atom::None => false,
                    // The program does not know what only its tests declare.
                    Atom::Instance(class, _) | Atom::Class(class, _) => {
                        role(function) == Role::Test || role(*class) != Role::Test
                    }
                    _ => true,
                });
                if !value.is_empty() {
                    found.push(((function, *name), value));
                }
            }
        }
        (found, evaluator.asked.take())
    }

    /// Joins what all calls hand over.
    pub(super) fn python_joined(given: &[Vec<PythonHands<'a>>]) -> PythonHanded<'a> {
        let mut found: PythonHanded<'a> = HashMap::default();
        for (parameter, value) in given.iter().flatten().flat_map(|(given, _)| given) {
            add(found.entry(*parameter).or_default(), value.clone());
        }
        // An object of any class: naming all of them helps nobody.
        found.retain(|_, value| value.len() <= MAX_ALTERNATIVES);
        found
    }

    /// Whether an `isinstance` check decides what the receiver of `reference` is.
    pub(super) fn python_narrowed(&self, file: u32, reference: &Ref) -> bool {
        reference.qualifier.as_deref().is_some_and(|path| {
            self.python_file(file)
                .locals
                .narrowed(reference.scope, path, reference.byte)
        })
    }

    /// What an exact relation becomes whose receiver has other values as well: in
    /// `x = Row(); x = rows["a"]; x.go()` the row is gone. `None` where it stays.
    pub(super) fn python_rebound(
        &self,
        file: u32,
        reference: &Ref,
        exact: &Outcome,
    ) -> Option<Outcome> {
        let Outcome::Targets(targets, Confidence::Exact) = exact else {
            return None;
        };
        let path = reference.qualifier.as_deref()?;
        let path = path
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)
            .unwrap_or(path);
        let end = path
            .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .unwrap_or(path.len());
        let name = &path[..end];
        let locals = &self.python_file(file).locals;
        if !locals.several(reference.scope, name) {
            return None;
        }
        let evaluator = Evaluator {
            index: self,
            steps: std::cell::Cell::new(MAX_STEPS),
            asked: std::cell::RefCell::default(),
        };
        let place = Place {
            file,
            scope: reference.scope,
            byte: Some(reference.byte),
            receiver: None,
            types: &[],
            called: None,
            depth: 0,
        };
        let value = evaluator.name(name, &place);
        let typed = self.python_typed(file, reference);
        if let Some(Outcome::Targets(found, _)) = &typed {
            let same = found
                .iter()
                .map(|(id, _)| id)
                .eq(targets.iter().map(|(id, _)| id));
            return (!same || !is_known(&value)).then_some(typed).flatten();
        }
        // `row = row.with_name("a")`: most likely the same again.
        let follows = locals
            .at(reference.scope, name, reference.byte)
            .is_some_and(|seen| {
                seen.open
                    || seen.values.iter().any(|(_, value)| {
                        value
                            .strip_prefix(name)
                            .is_some_and(|rest| rest.starts_with(['.', '(']))
                    })
            });
        if !follows {
            return Some(typed.unwrap_or(Outcome::Unresolved));
        }
        let weaker = targets
            .iter()
            .map(|&(id, _)| (id, Confidence::Inferred))
            .collect();
        Some(Outcome::Targets(weaker, Confidence::Inferred))
    }

    /// The member that `receiver.name` means, or the function a local name holds.
    pub(super) fn python_typed(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        self.python_typed_or_library(file, reference)
            .map(|(outcome, _)| outcome)
    }

    /// The same, and whether the receiver is an object of Python's own library, so that no name
    /// of the root can be meant.
    pub(super) fn python_typed_or_library(
        &self,
        file: u32,
        reference: &Ref,
    ) -> Option<(Outcome, bool)> {
        let evaluator = Evaluator {
            index: self,
            steps: std::cell::Cell::new(MAX_STEPS),
            asked: std::cell::RefCell::default(),
        };
        let place = Place {
            file,
            scope: reference.scope,
            byte: Some(reference.byte),
            receiver: None,
            types: &[],
            called: None,
            depth: 0,
        };
        let name = reference.name.as_str();
        let Some(qualifier) = reference.qualifier.as_deref() else {
            if reference.kind != RefKind::Call {
                return None;
            }
            // `make = Disk; make()`
            if !self.python_binds(file, reference) {
                return None;
            }
            let value = evaluator.name(name, &place);
            let targets: Targets = value
                .iter()
                .filter_map(|atom| match atom {
                    Atom::Class(id, _) | Atom::Function(id, _) => Some((*id, Confidence::Inferred)),
                    _ => None,
                })
                .collect();
            return (!targets.is_empty())
                .then_some((Outcome::Targets(targets, Confidence::Inferred), false));
        };
        let written;
        let expression = if let Some(steps) = qualifier.strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)
        {
            written = steps.replace(',', ".");
            &written
        } else if qualifier.split('.').all(is_identifier) {
            qualifier
        } else {
            #[cfg(feature = "lang-python")]
            {
                written = crate::extract::python_types::expression(qualifier);
                &written
            }
            #[cfg(not(feature = "lang-python"))]
            return None;
        };
        let receiver = evaluator.value(expression, &place);
        // However far the value was followed: its members are looked up.
        evaluator.steps.set(evaluator.steps.get().max(MEMBER_STEPS));
        let mut targets = Targets::new();
        for atom in &receiver {
            let found = evaluator.targets(atom, reference, &place);
            targets.extend(found.into_iter().map(|id| (id, Confidence::Inferred)));
        }
        targets.sort_unstable();
        targets.dedup_by_key(|(id, _)| *id);
        if !targets.is_empty() {
            return Some((Outcome::Targets(targets, Confidence::Inferred), false));
        }
        let outside = is_known(&receiver)
            && receiver.iter().all(|atom| {
                matches!(
                    atom,
                    Atom::External
                        | Atom::Library
                        | Atom::Standard(..)
                        | Atom::StandardClass(..)
                        | Atom::None
                )
            });
        // The calls that are known say what a parameter can be, never what it cannot be.
        let whole = evaluator.asked.borrow().is_empty();
        let library = !receiver.contains(&Atom::External) && receiver != [Atom::None];
        (outside && whole).then_some((Outcome::External, library))
    }
}

impl<'a> Evaluator<'_, 'a> {
    fn symbol(&self, id: u32) -> &GraphSymbol {
        &self.index.symbols[id as usize]
    }

    /// The statements of the file of a symbol and its index there.
    fn home(&self, id: u32) -> (&PythonFile<'a>, u32, u32) {
        let file = self.symbol(id).file;
        (
            self.index.python_file(file),
            file,
            id - self.index.base[file as usize],
        )
    }

    // ------------------------------------------------------------------ targets

    /// The functions and classes that `reference` reaches through one receiver.
    fn targets(&self, receiver: &Atom, reference: &Ref, place: &Place) -> Ids {
        let index = self.index;
        let name = reference.name.as_str();
        let (class, arguments, from) = match receiver {
            Atom::Instance(class, arguments) | Atom::Class(class, arguments) => {
                (*class, arguments.as_slice(), 0)
            }
            Atom::Super(class, receiver) => match &**receiver {
                Atom::Instance(own, arguments) | Atom::Class(own, arguments) => {
                    let (order, _) = self.order(*own, arguments, place);
                    let from = order.iter().position(|(id, _)| id == class);
                    (*own, arguments.as_slice(), from.map_or(1, |at| at + 1))
                }
                _ => return Ids::new(),
            },
            Atom::Module(module) => {
                return index
                    .python_possible(*module, name)
                    .into_iter()
                    .filter(|&id| {
                        let kind = self.symbol(id).kind;
                        kind.is_callable() || kind.is_type()
                    })
                    .collect();
            }
            _ => return Ids::new(),
        };
        for (owner, _) in self.order(class, arguments, place).0.iter().skip(from) {
            let mut members = index.members_direct(*owner, name);
            members.retain(|id| self.symbol(*id).kind != SymKind::Const);
            if members.is_empty() {
                let (home, _, local) = self.home(*owner);
                if home.fields.contains_key(&(local, name)) {
                    return Ids::new();
                }
                continue;
            }
            let access = if reference.kind == RefKind::Call {
                RefKind::Value
            } else {
                reference.kind
            };
            if let Some(outcome) =
                index.python_property_access(&members, access, Confidence::Inferred)
            {
                return match outcome {
                    Outcome::Targets(targets, _) => targets.into_iter().map(|(id, _)| id).collect(),
                    _ => Ids::new(),
                };
            }
            let last = members
                .iter()
                .copied()
                .max_by_key(|id| self.symbol(*id).line);
            let Some(member) = last else { continue };
            if self.symbol(member).flags & facts::FLAG_PYTHON_ABSTRACT_STUB != 0 {
                let from_test = index.input.files[place.file as usize].role == Role::Test
                    || place.scope.is_some_and(|scope| {
                        index.is_test(index.base[place.file as usize] + scope)
                    });
                if let Some(found) =
                    index.python_stub_implementations(*owner, name, reference.arity, from_test)
                {
                    let mut all: Ids = smallvec::smallvec![member];
                    all.extend(found);
                    return all;
                }
            }
            return smallvec::smallvec![member];
        }
        Ids::new()
    }

    // ------------------------------------------------------------------ expressions

    fn deeper<'p>(&self, place: &Place<'p>) -> Option<Place<'p>> {
        let steps = self.steps.get();
        if steps == 0 || place.depth >= MAX_DEPTH {
            TYPING_LIMIT_HITS.set(TYPING_LIMIT_HITS.get().wrapping_add(1));
            return None;
        }
        self.steps.set(steps - 1);
        Some(Place {
            depth: place.depth + 1,
            ..place.clone()
        })
    }

    fn value(&self, text: &str, place: &Place) -> Type {
        let Some(place) = self.deeper(place) else {
            return unknown();
        };
        let mut cursor = Cursor::new(text);
        self.alternatives(&mut cursor, &place)
    }

    /// The value of an expression that stands in the facts, read once per place.
    fn stated(&self, text: &'a str, place: &Place) -> Type {
        // `self` in the value of a field is a plain object nearly always.
        let receiver = match place.receiver {
            None => None,
            Some(Atom::Instance(class, known)) if known.is_empty() => Some((*class, false)),
            Some(Atom::Class(class, known)) if known.is_empty() => Some((*class, true)),
            Some(_) => return self.value(text, place),
        };
        if !place.types.is_empty() || place.called.is_some() || !RESOLVING.get() {
            return self.value(text, place);
        }
        let asked = (
            place.file,
            place.scope,
            place.byte,
            text.as_ptr() as usize,
            receiver,
        );
        let follow = || self.value(text, place);
        // The parameters that a remembered value depends on are remembered with it.
        let before = self.asked.take();
        let value = known::remembered(&VALUES, asked, unknown, follow);
        let mut parameters = self.asked.take();
        HANDED_VALUES.with_borrow_mut(|handed| {
            if !parameters.is_empty() {
                handed.insert(asked, parameters.clone());
            } else if let Some(known) = handed.get(&asked) {
                parameters.clone_from(known);
            }
        });
        parameters.extend(before);
        parameters.sort_unstable();
        parameters.dedup();
        self.asked.replace(parameters);
        value
    }

    fn alternatives(&self, cursor: &mut Cursor, place: &Place) -> Type {
        let mut all = self.steps_of(cursor, place);
        while cursor.eat(b'|') {
            let more = self.steps_of(cursor, place);
            add(&mut all, more);
        }
        all
    }

    fn steps_of(&self, cursor: &mut Cursor, place: &Place) -> Type {
        let start = cursor.at;
        let mut plain = false;
        let mut value = match cursor.peek() {
            b'?' => {
                cursor.at += 1;
                unknown()
            }
            b'<' => {
                cursor.at += 1;
                let text = cursor.bracket(b'<', b'>');
                self.annotation(text, place)
            }
            b'@' => {
                cursor.at += 1;
                let instance = cursor.word() == "self";
                self.receiver(place, instance)
            }
            b'#' => {
                cursor.at += 1;
                let base = self.index.base[place.file as usize];
                match cursor.word().parse::<u32>() {
                    Ok(function) => self.symbol_value(base + function, place),
                    Err(_) => unknown(),
                }
            }
            b'$' => {
                cursor.at += 1;
                self.handed(cursor.word(), place)
            }
            b'%' => {
                cursor.at += 1;
                self.fixture(cursor.word(), place)
            }
            b'~' => {
                cursor.at += 1;
                vec![Atom::Standard(
                    Standard::Items,
                    vec![self.steps_of(cursor, place)],
                )]
            }
            b'&' => {
                cursor.at += 1;
                vec![Atom::Standard(
                    Standard::Awaitable,
                    vec![self.steps_of(cursor, place)],
                )]
            }
            b'^' => {
                cursor.at += 1;
                let gives = self.steps_of(cursor, place);
                vec![Atom::Standard(Standard::Callable, vec![gives])]
            }
            b'*' => {
                cursor.at += 1;
                let given = self.steps_of(cursor, place);
                if self.index.python_module("contextlib").is_some() {
                    // The root replaces the module of the decorator.
                    unknown()
                } else {
                    vec![Atom::Standard(Standard::Manager, vec![given])]
                }
            }
            b'[' => {
                cursor.at += 1;
                let item = self.alternatives(cursor, place);
                cursor.eat(b']');
                vec![Atom::Standard(Standard::Items, vec![item])]
            }
            b'{' => {
                cursor.at += 1;
                let first = self.alternatives(cursor, place);
                let value = if cursor.eat(b':') {
                    let second = self.alternatives(cursor, place);
                    vec![Atom::Standard(Standard::Mapping, vec![first, second])]
                } else {
                    vec![Atom::Standard(Standard::Items, vec![first])]
                };
                cursor.eat(b'}');
                value
            }
            b'(' => {
                cursor.at += 1;
                let mut parts = Vec::new();
                let mut tuple = cursor.peek() == b',';
                while !matches!(cursor.peek(), b')' | b',' | 0) {
                    parts.push(self.alternatives(cursor, place));
                    tuple |= cursor.peek() == b',';
                    if !cursor.eat(b',') {
                        break;
                    }
                }
                cursor.eat(b',');
                cursor.eat(b')');
                if tuple {
                    vec![Atom::Standard(Standard::Tuple, parts)]
                } else {
                    parts.pop().unwrap_or_else(unknown)
                }
            }
            _ => {
                let name = cursor.word();
                if name.is_empty() {
                    cursor.at = cursor.text.len();
                    return unknown();
                }
                plain = true;
                self.name(name, place)
            }
        };
        loop {
            match cursor.peek() {
                b'.' => {
                    cursor.at += 1;
                    let name = cursor.word();
                    let path = &cursor.text[start..cursor.at];
                    // `self.disk = Disk()` holds until the next assignment.
                    let seen = plain.then(|| self.seen_path(path, place)).flatten();
                    value = match seen {
                        Some((held, false)) if is_known(&held) => held,
                        Some((mut held, _)) => {
                            held.retain(|atom| *atom != Atom::Unknown);
                            add(&mut held, self.attribute(&value, name, place));
                            held
                        }
                        None => self.attribute(&value, name, place),
                    };
                }
                b'(' => {
                    cursor.at += 1;
                    plain = false;
                    let mut arguments = Vec::new();
                    while !matches!(cursor.peek(), b')' | 0) {
                        arguments.push(self.alternatives(cursor, place));
                        if !cursor.eat(b',') {
                            break;
                        }
                    }
                    cursor.eat(b')');
                    value = self.call(&value, &arguments, place);
                }
                b'[' => {
                    cursor.at += 1;
                    let index = cursor.bracket(b'[', b']');
                    let path = &cursor.text[start..cursor.at];
                    // `row["disk"] = Disk()`
                    let seen = (plain && index.starts_with('"'))
                        .then(|| self.seen_path(path, place))
                        .flatten();
                    plain = false;
                    value = match seen {
                        Some((held, false)) if is_known(&held) => held,
                        Some((mut held, _)) => {
                            held.retain(|atom| *atom != Atom::Unknown);
                            add(&mut held, self.element(&value, index, place));
                            held
                        }
                        None => self.element(&value, index, place),
                    };
                }
                b'!' => {
                    cursor.at += 1;
                    plain = false;
                    let sign = cursor.peek();
                    if matches!(sign, b'+' | b'-') {
                        cursor.at += 2;
                        let text = cursor.bracket(b'<', b'>');
                        // The check says what the value is, however far that one was followed.
                        let left = self.steps.get();
                        self.steps.set(left.max(CHECK_STEPS));
                        let classes = self.classes_named(text, place);
                        // The reserve gives nothing to what comes behind it.
                        self.steps.set(self.steps.get().min(left));
                        value = if sign == b'+' {
                            // Not every value of a field is known: the check says more.
                            let field = cursor.text[start..cursor.at]
                                .split('!')
                                .next()
                                .is_some_and(|path| path.contains('.'));
                            let is_class =
                                |atom: &Atom| matches!(atom, Atom::Instance(..) | Atom::Class(..));
                            let partial = !self.asked.borrow().is_empty();
                            let stated = classes.iter().all(is_class);
                            if field && stated {
                                classes
                            } else if partial && stated {
                                // The known calls hand over some of the objects of the class.
                                let mut all = self.checked(value, classes.clone(), place);
                                add(&mut all, classes);
                                all
                            } else {
                                self.checked(value, classes, place)
                            }
                        } else {
                            self.without(value, &classes, place)
                        };
                        continue;
                    }
                    let step = cursor.word();
                    value = match step {
                        "i" => self.items(&value, false, place),
                        "A" => self.items(&value, true, place),
                        "a" => self.awaited(&value, place),
                        "e" => self.entered(&value, "__enter__", place),
                        "E" => {
                            let entered = self.entered(&value, "__aenter__", place);
                            self.awaited_result(&value, entered, place)
                        }
                        _ if step.starts_with("__") => self.computed(&value, step, place),
                        _ if step.starts_with('m') => self.matched(&value, &step[1..], place),
                        _ if step.starts_with(['c', 'k']) => self.lambda_takes(&value, step, place),
                        part => self.part(&value, part, place),
                    };
                }
                _ => return value,
            }
        }
    }

    /// The classes of a check: `Disk`, or `KINDS` for `KINDS = (Disk, Lamp)`.
    fn classes_named(&self, text: &str, place: &Place) -> Type {
        let named = if is_identifier(text) {
            self.name(text, place)
        } else {
            Type::new()
        };
        let parts = match named.as_slice() {
            [Atom::Standard(Standard::Tuple, parts)] => parts.concat(),
            [Atom::Standard(Standard::Tuples | Standard::Items, item)] => item.concat(),
            _ => Type::new(),
        };
        let made: Option<Type> = parts
            .into_iter()
            .map(|atom| match atom {
                Atom::Class(class, known) => Some(Atom::Instance(class, known)),
                Atom::StandardClass(kind, known) => Some(Atom::Standard(kind, known)),
                _ => None,
            })
            .collect();
        match made {
            Some(made) if !made.is_empty() => made,
            _ => self.annotation(text, place),
        }
    }

    // ------------------------------------------------------------------ names

    /// What the parameter `7_row` gets: from the call whose result is read, else from all calls.
    fn handed(&self, parameter: &str, place: &Place) -> Type {
        let Some((function, name)) = parameter.split_once('_') else {
            return unknown();
        };
        let Ok(function) = function.parse::<u32>() else {
            return unknown();
        };
        let function = self.index.base[place.file as usize] + function;
        self.asked.borrow_mut().push(parameter_key(function, name));
        let all = self.index.python_handed.get(&(function, name));
        if let Some((called, arguments)) = place.called
            && called == function
        {
            let takes = self.index.takes.get(&function).into_iter().flatten();
            let given = takes
                .filter(|(_, taken)| *taken == name)
                .find_map(|(key, _)| arguments.get(key.parse::<usize>().ok()?));
            return match (given, all) {
                (Some(given), _) if is_known(given) => given.clone(),
                // One of several calls: which of their classes comes back is open.
                (_, Some(all)) if all.len() == 1 => all.clone(),
                _ => unknown(),
            };
        }
        all.cloned().unwrap_or_else(unknown)
    }

    fn receiver(&self, place: &Place, instance: bool) -> Type {
        let own;
        let receiver = match place.receiver {
            Some(receiver) => receiver,
            None => {
                let Some(class) = self.enclosing_class(place) else {
                    return unknown();
                };
                own = Atom::Instance(class, Vec::new());
                &own
            }
        };
        match (receiver, instance) {
            (Atom::Instance(class, arguments), false) => {
                vec![Atom::Class(*class, arguments.clone())]
            }
            (Atom::Class(class, arguments), true) => {
                vec![Atom::Instance(*class, arguments.clone())]
            }
            (receiver, _) => vec![receiver.clone()],
        }
    }

    /// What a pytest fixture gives to the test or fixture at `place`.
    fn fixture(&self, name: &str, place: &Place) -> Type {
        let Some((id, yields)) = self.index.python_fixture(name, place.file, place.scope) else {
            return unknown();
        };
        let Some(place) = &self.deeper(place) else {
            return unknown();
        };
        let receiver = self
            .enclosing_class(place)
            .filter(|_| self.symbol(id).parent != NONE)
            .map(|class| Atom::Instance(class, Vec::new()));
        let mut given = self.result(id, receiver.as_ref(), &[], place);
        let waiting = |value: &Type| {
            value
                .iter()
                .any(|atom| matches!(atom, Atom::Standard(Standard::Awaitable, _)))
        };
        if waiting(&given) {
            given = self.awaited(&given, place);
        }
        if yields {
            given = self.items(&given, false, place);
        }
        given
    }

    fn enclosing_class(&self, place: &Place) -> Option<u32> {
        self.index.python_class_around(place.file, place.scope)
    }

    /// The values that locals and names around the function give `name`.
    fn local(&self, name: &str, place: &Place) -> Option<(Seen<'a>, Option<u32>)> {
        let byte = place.byte?;
        let locals = &self.index.python_file(place.file).locals;
        // `def make(kind=kind)`: what the name is outside.
        let outer = |seen: &Seen| matches!(seen.values.as_slice(), [(_, value)] if *value == name);
        if let Some(seen) = locals.at(place.scope, name, byte)
            && !outer(&seen)
        {
            return Some((seen, place.scope));
        }
        let base = self.index.base[place.file as usize];
        let mut scope = place.scope;
        while let Some(index) = scope {
            let symbol = self.symbol(base + index);
            scope = Some(symbol.parent)
                .filter(|&parent| parent != NONE)
                .map(|parent| parent - base);
            let inner = scope.is_none_or(|scope| self.symbol(base + scope).kind.is_type());
            if inner {
                continue;
            }
            if let Some(seen) = locals.captured(scope, name)
                && !outer(&seen)
            {
                return Some((seen, scope));
            }
        }
        None
    }

    /// The value of a path such as `self.disk` and whether other values are possible.
    fn seen_path(&self, path: &str, place: &Place) -> Option<(Type, bool)> {
        let byte = place.byte?;
        let locals = &self.index.python_file(place.file).locals;
        let seen = locals.at(place.scope, path, byte)?;
        let mut open = seen.open;
        // `row.disk = Disk(); row = other()`: the disk is gone.
        let root = path.split(['.', '[']).next().unwrap_or(path);
        if let Some(&(from, _)) = seen.values.first()
            && let Some(certain) = locals.renewed(place.scope, root, from, byte)
        {
            if certain {
                return None;
            }
            open = true;
        }
        Some((self.seen(&seen, place.scope, place), open))
    }

    fn seen(&self, seen: &Seen<'a>, scope: Option<u32>, place: &Place) -> Type {
        let read = |at: u32, value: &'a str| {
            self.stated(
                value,
                &Place {
                    scope,
                    byte: Some(at),
                    ..place.clone()
                },
            )
        };
        let mut all = Type::new();
        for &(at, value) in &seen.values {
            add(&mut all, read(at, value));
        }
        // `row: Row | Page` says more than the check that already took one of them away.
        let checked = seen.narrowed
            && (is_known(&all) || seen.values.iter().any(|(_, value)| value.contains("!-")));
        match seen.declared.filter(|_| !checked) {
            Some((at, value)) if !is_known(&all) || all.iter().any(is_outside) => read(at, value),
            _ if all.is_empty() => unknown(),
            _ => all,
        }
    }

    fn name(&self, name: &str, place: &Place) -> Type {
        if name == "None" {
            return vec![Atom::None];
        }
        if let Some((seen, scope)) = self.local(name, place) {
            return self.seen(&seen, scope, place);
        }
        let index = self.index;
        let base = index.base[place.file as usize];
        // Functions and classes defined inside the functions around the place.
        let mut scope = place.scope.map(|scope| base + scope);
        let mut own = true;
        while let Some(id) = scope {
            let symbol = self.symbol(id);
            if own || !symbol.kind.is_type() {
                let inner = index
                    .by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .rfind(|&inner| self.symbol(inner).parent == id);
                if let Some(inner) = inner {
                    return self.symbol_value(inner, place);
                }
                if symbol.kind.is_type() {
                    let (home, _, local) = self.home(id);
                    if let Some(held) = home.fields.get(&(local, name)) {
                        return self.held(held, place);
                    }
                }
            }
            own = false;
            scope = Some(symbol.parent).filter(|&parent| parent != NONE);
        }
        let Some(imports) = index.file_imports.get(place.file as usize) else {
            return unknown();
        };
        let mut found = index.python_imported(place.file, imports, place.scope, name);
        if found.is_some()
            && let Some(held) = index.python_file(place.file).variables.get(name)
        {
            // `disk = other()` behind `from disks import disk`; `disk = None` only stands in when
            // the import fails.
            let here = Place::of_module(place.file, place.depth);
            if self.held(held, &here) != [Atom::None] {
                found = None;
            }
        }
        if let Some((target, source)) = found {
            match target {
                Some(Target::Module(module)) => return vec![Atom::Module(module)],
                Some(Target::Symbols(symbols)) => {
                    let mut all = Type::new();
                    for id in symbols {
                        add(&mut all, self.symbol_value(id, place));
                    }
                    return all;
                }
                Some(Target::External(top)) => return self.imported(&top, name),
                // A variable of the module is no symbol.
                None => {
                    let found =
                        source.and_then(|(module, name)| self.module_value(module, &name, place));
                    return found.unwrap_or_else(unknown);
                }
            }
        }
        let module = index.module_of(place.file);
        if let Some(found) = self.own_value(module, place.file, name, place) {
            return found;
        }
        for &module in imports.globs.iter().rev() {
            if index.python_star_offers(module, name)
                && let Some(found) = self.module_value(module, name, place)
            {
                return found;
            }
        }
        if let Some(found) = self.brought_along(module, place.file, imports, name, place) {
            return found;
        }
        self.outside(name)
    }

    /// Two ways to a name that no statement of the module binds: `from .rows import Row` in a
    /// package makes `rows` a name of it, and a value of a field was read inside the function
    /// that imports the name.
    fn brought_along(
        &self,
        module: u32,
        file: u32,
        imports: &Imports,
        name: &str,
        place: &Place,
    ) -> Option<Type> {
        let index = self.index;
        if super::python::is_package(&index.input.files[file as usize].path) {
            let child = format!("{}.{name}", index.modules.modules[module as usize].name);
            if let Some(module) = index.python_module(&child) {
                return Some(vec![Atom::Module(module)]);
            }
        }
        let candidates = imports.python_names.as_ref()?.get(name)?;
        let first = candidates.first()?;
        let same = candidates.iter().all(|other| other.target == first.target);
        match first.target.as_ref().filter(|_| same)? {
            Target::Module(module) => Some(vec![Atom::Module(*module)]),
            Target::Symbols(symbols) => {
                let mut all = Type::new();
                for &id in symbols {
                    add(&mut all, self.symbol_value(id, place));
                }
                Some(all)
            }
            Target::External(top) => Some(self.imported(top, name)),
        }
    }

    /// A name that no file of the root defines: a builtin or something imported.
    fn outside(&self, name: &str) -> Type {
        self.outside_of(name, super::python::is_builtin(name))
    }

    fn imported(&self, top: &str, name: &str) -> Type {
        self.outside_of(name, super::python::is_standard_module(top))
    }

    fn outside_of(&self, name: &str, library: bool) -> Type {
        let name = name.rsplit('.').next().unwrap_or(name);
        vec![match (standard_type(name), known_function(name)) {
            (Some(kind), _) => Atom::StandardClass(kind, Vec::new()),
            (None, Some(known)) => Atom::Known(known),
            (None, None) if library => Atom::Library,
            (None, None) => Atom::External,
        }]
    }

    /// A function, class or variable that the file itself defines.
    fn own_value(&self, module: u32, file: u32, name: &str, place: &Place) -> Option<Type> {
        let index = self.index;
        let mut symbols = index.module_symbol(module, name, None);
        symbols.retain(|id| {
            let symbol = self.symbol(*id);
            symbol.file == file && symbol.kind != SymKind::Mod
        });
        let variable = index.python_file(file).variables.get(name);
        if symbols.is_empty() && variable.is_none() {
            return None;
        }
        let mut all = Type::new();
        if let Some(held) = variable {
            let here = Place::of_module(file, place.depth);
            add(&mut all, self.held(held, &here));
        }
        // `load = other` puts another function in the place of the defined one.
        if !is_known(&all) || all == [Atom::None] {
            all.retain(|atom| !matches!(atom, Atom::Unknown | Atom::None));
            for id in symbols {
                if !matches!(self.symbol(id).kind, SymKind::Const | SymKind::Var) {
                    add(&mut all, self.symbol_value(id, place));
                }
            }
        }
        Some(if all.is_empty() { unknown() } else { all })
    }

    /// `name` as other files see it in `module`.
    fn module_value(&self, module: u32, name: &str, place: &Place) -> Option<Type> {
        let place = &self.deeper(place)?;
        let index = self.index;
        let exported = index.python_possible(module, name);
        if !exported.is_empty() {
            let mut all = Type::new();
            for id in exported {
                add(&mut all, self.symbol_value(id, place));
            }
            return Some(all);
        }
        for &file in index.modules.files_of(module) {
            if let Some(found) = self.own_value(module, file, name, place) {
                return Some(found);
            }
            let imports = index.file_imports.get(file as usize)?;
            match index.python_imported(file, imports, None, name) {
                Some((Some(Target::Module(module)), _)) => return Some(vec![Atom::Module(module)]),
                Some((Some(Target::External(top)), _)) => return Some(self.imported(&top, name)),
                Some((None, Some((source, name)))) if source != module => {
                    return self.module_value(source, &name, place);
                }
                _ => {}
            }
            for &glob in imports.globs.iter().rev() {
                if glob != module
                    && index.python_star_offers(glob, name)
                    && let Some(found) = self.module_value(glob, name, place)
                {
                    return Some(found);
                }
            }
        }
        let child = format!("{}.{name}", index.modules.modules[module as usize].name);
        index
            .python_module(&child)
            .map(|module| vec![Atom::Module(module)])
    }

    fn symbol_value(&self, id: u32, place: &Place) -> Type {
        let symbol = self.symbol(id);
        if symbol.kind.is_type() {
            return vec![Atom::Class(id, Vec::new())];
        }
        if symbol.kind.is_callable() {
            return self.function(id, None, place);
        }
        if symbol.kind == SymKind::Mod {
            return vec![Atom::Module(self.index.module_of(symbol.file))];
        }
        let (home, file, _) = self.home(id);
        let Some(held) = home.variables.get(symbol.name.as_str()) else {
            return unknown();
        };
        self.held(held, &Place::of_module(file, place.depth))
    }

    /// The function, or the one a decorator of the root puts in its place when that says what it
    /// gives back.
    fn function(&self, id: u32, receiver: Option<Box<Atom>>, place: &Place) -> Type {
        let mut value = vec![Atom::Function(id, receiver)];
        let (home, file, local) = self.home(id);
        let (Some(decorators), Some(place)) = (home.decorators.get(&local), self.deeper(place))
        else {
            return value;
        };
        let parent = self.symbol(id).parent;
        let here = Place {
            file,
            scope: (parent != NONE).then(|| parent - self.index.base[file as usize]),
            byte: None,
            receiver: None,
            types: &[],
            called: None,
            depth: place.depth,
        };
        for text in decorators {
            let decorator = self.value(text, &here);
            // `@lazy` with `class lazy: def __get__(self, ..)`: an object that stands for the value.
            if let [Atom::Class(class, _)] = decorator.as_slice()
                && self.getter_of(*class, &here).is_some()
            {
                return self.call(&decorator, std::slice::from_ref(&value), &here);
            }
            if !matches!(decorator.as_slice(), [Atom::Function(..)]) {
                continue;
            }
            let made = self.call(&decorator, std::slice::from_ref(&value), &here);
            let [Atom::Function(other, _)] = made.as_slice() else {
                continue;
            };
            let given = self.call(&made, &[], &here);
            if *other != id && is_known(&given) && !given.iter().any(is_outside) {
                value = made;
            }
        }
        value
    }

    fn held(&self, held: &Held<'a>, place: &Place) -> Type {
        if let Some(declared) = held.declared {
            return self.stated(declared, place);
        }
        let mut all = Type::new();
        for value in &held.values {
            add(&mut all, self.stated(value, place));
        }
        // `self.disk = None` in front of the value it gets later.
        if all.len() > 1 {
            all.retain(|atom| *atom != Atom::None);
        }
        if all.is_empty() { unknown() } else { all }
    }

    // ------------------------------------------------------------------ annotations

    /// An instance of the annotated type.
    fn annotation(&self, text: &str, place: &Place) -> Type {
        let Some(place) = &self.deeper(place) else {
            return unknown();
        };
        let mut all = Type::new();
        for part in split(text, b'|') {
            add(&mut all, self.annotated(part, place));
        }
        if all.is_empty() { unknown() } else { all }
    }

    fn annotated(&self, text: &str, place: &Place) -> Type {
        let text = text.trim_matches(['(', ')']);
        let (path, arguments) = match text.split_once('[') {
            Some((path, rest)) => (path, split(rest.strip_suffix(']').unwrap_or(rest), b',')),
            None => (text, Vec::new()),
        };
        let name = path.rsplit('.').next().unwrap_or(path);
        if !path.split('.').all(is_identifier) {
            return unknown();
        }
        if let Some((_, value)) = place.types.iter().rev().find(|(known, _)| known == path) {
            return value.clone();
        }
        if name == "None" {
            return vec![Atom::None];
        }
        if let Some(bound) = self.type_bound(place.file, path) {
            return self.annotation(bound, place);
        }
        // The names of a type are never values of the function.
        let here = Place {
            byte: None,
            ..place.clone()
        };
        let mut segments = path.split('.');
        let mut named = self.name(segments.next().unwrap_or_default(), &here);
        for segment in segments {
            named = self.attribute(&named, segment, &here);
        }
        let mut all = Type::new();
        for atom in named {
            let made = match atom {
                Atom::Class(class, known) => {
                    let arguments = if arguments.is_empty() {
                        known
                    } else {
                        arguments
                            .iter()
                            .map(|text| self.annotation(text, place))
                            .collect()
                    };
                    vec![Atom::Instance(class, arguments)]
                }
                // `type Rows = list[Row]`
                Atom::StandardClass(kind, known) if arguments.is_empty() && !known.is_empty() => {
                    vec![Atom::Standard(kind, known)]
                }
                Atom::StandardClass(kind, _) => self.standard(kind, &arguments, place),
                Atom::External | Atom::Library | Atom::Known(_) => {
                    let library = atom != Atom::External;
                    self.special(name, &arguments, library, place)
                }
                // A name for a type with arguments, or a type parameter without a value.
                Atom::Instance(..) | Atom::Standard(..) | Atom::None => vec![atom],
                _ => unknown(),
            };
            add(&mut all, made);
        }
        if all.is_empty() { unknown() } else { all }
    }

    fn standard(&self, kind: Standard, arguments: &[&str], place: &Place) -> Type {
        let read = |text: &&str| self.annotation(text, place);
        if kind == Standard::Tuple && arguments.last() == Some(&"...") {
            return vec![Atom::Standard(
                Standard::Tuples,
                arguments[..1].iter().map(read).collect(),
            )];
        }
        if kind == Standard::Callable {
            return vec![Atom::Standard(
                kind,
                arguments.last().into_iter().map(read).collect(),
            )];
        }
        vec![Atom::Standard(kind, arguments.iter().map(read).collect())]
    }

    /// Forms of `typing` and types outside of the root.
    fn special(&self, name: &str, arguments: &[&str], library: bool, place: &Place) -> Type {
        let first = || {
            arguments
                .first()
                .map_or_else(unknown, |text| self.annotation(text, place))
        };
        match name {
            "Any" | "object" | "TypeVar" => unknown(),
            "Self" => self.receiver(place, true),
            "Optional" => {
                let mut value = first();
                add(&mut value, vec![Atom::None]);
                value
            }
            "Union" => {
                let mut all = Type::new();
                for text in arguments {
                    add(&mut all, self.annotation(text, place));
                }
                if all.is_empty() { unknown() } else { all }
            }
            "Annotated" | "Final" | "ClassVar" | "Required" | "NotRequired" | "ReadOnly"
            | "InitVar" => first(),
            "type" | "Type" => first()
                .into_iter()
                .map(|atom| match atom {
                    Atom::Instance(class, arguments) => Atom::Class(class, arguments),
                    Atom::Standard(kind, arguments) => Atom::StandardClass(kind, arguments),
                    atom => atom,
                })
                .collect(),
            _ if library => vec![Atom::Library],
            _ => vec![Atom::External],
        }
    }

    // ------------------------------------------------------------------ classes

    /// The class and its bases in the order of lookup, and what no file of the root defines.
    fn order(&self, class: u32, arguments: &[Type], place: &Place) -> (Order, Type) {
        let mut order = Order::new();
        let mut outside = Type::new();
        self.collect_order(class, arguments, place, &mut order, &mut outside);
        keep_last(&mut order, |(id, _)| *id);
        (order, outside)
    }

    fn collect_order(
        &self,
        class: u32,
        arguments: &[Type],
        place: &Place,
        order: &mut Order,
        outside: &mut Type,
    ) {
        let Some(place) = self.deeper(place) else {
            outside.push(Atom::Unknown);
            return;
        };
        if order.len() >= MAX_BASES {
            return;
        }
        order.push((class, arguments.to_vec()));
        let (home, file, local) = self.home(class);
        let Some(bases) = home.bases.get(&local) else {
            return;
        };
        let types = self.bound(class, arguments);
        let here = Place {
            file,
            scope: Some(self.symbol(class).parent)
                .filter(|&parent| parent != NONE)
                .map(|parent| parent - self.index.base[file as usize]),
            byte: None,
            receiver: None,
            types: &types,
            called: None,
            depth: place.depth,
        };
        for base in bases {
            let text = base.trim_matches(['<', '>']);
            if matches!(type_head(text), "Generic" | "Protocol") {
                continue;
            }
            for atom in self.annotation(text, &here) {
                match atom {
                    Atom::Instance(base, arguments) if base != class => {
                        self.collect_order(base, &arguments, &here, order, outside);
                    }
                    atom => add(outside, vec![atom]),
                }
            }
        }
    }

    /// The type parameters of a class with their arguments.
    fn bound(&self, class: u32, arguments: &[Type]) -> Vec<(String, Type)> {
        if arguments.is_empty() {
            return Vec::new();
        }
        let (home, file, local) = self.home(class);
        let Some(bases) = home.bases.get(&local) else {
            return Vec::new();
        };
        let texts = || bases.iter().map(|base| base.trim_matches(['<', '>']));
        let mut names: Vec<&str> = Vec::new();
        let stated = texts()
            .find(|text| text.contains('[') && matches!(type_head(text), "Generic" | "Protocol"));
        let words = |text: &'_ str| -> Vec<String> {
            text.split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                .filter(|word| !word.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let candidates: Vec<String> = match stated {
            Some(text) => words(text).into_iter().skip(1).collect(),
            None => texts()
                .flat_map(words)
                .filter(|name| self.is_type_parameter(file, name))
                .collect(),
        };
        for name in &candidates {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        names
            .into_iter()
            .map(str::to_owned)
            .zip(arguments.iter().cloned())
            .collect()
    }

    fn is_type_parameter(&self, file: u32, name: &str) -> bool {
        let is_parameter = |file: u32, name: &str| {
            self.index
                .python_file(file)
                .variables
                .get(name)
                .is_some_and(|held| {
                    held.values.iter().any(|value| {
                        let made = value.split_once('<').map_or(*value, |(made, _)| made);
                        matches!(
                            made.trim_end_matches(')').rsplit('.').next(),
                            Some("TypeVar(" | "ParamSpec(")
                        )
                    })
                })
        };
        if is_parameter(file, name) {
            return true;
        }
        let Some(imports) = self.index.file_imports.get(file as usize) else {
            return false;
        };
        match self.index.python_imported(file, imports, None, name) {
            Some((Some(Target::Symbols(symbols)), _)) => symbols
                .iter()
                .any(|&id| is_parameter(self.symbol(id).file, self.symbol(id).name.as_str())),
            Some((None, Some((module, name)))) => self
                .index
                .modules
                .files_of(module)
                .iter()
                .any(|&file| is_parameter(file, &name)),
            _ => false,
        }
    }

    /// `Row` for `T = TypeVar("T", bound=Row)` where nothing tells more.
    fn type_bound(&self, file: u32, name: &str) -> Option<&'a str> {
        let held = self.index.python_file(file).variables.get(name)?;
        let [value] = held.values.as_slice() else {
            return None;
        };
        let (made, bound) = value.split_once('<')?;
        matches!(made.rsplit('.').next(), Some("TypeVar(")).then_some(())?;
        bound.strip_suffix(">)")
    }

    /// The type parameters of a class with what the arguments of its constructor, or the values of
    /// its fields, say about them: `Box(Row())`.
    fn made_with(&self, class: u32, arguments: &[Type], place: &Place) -> Vec<Type> {
        let (home, file, local) = self.home(class);
        // Most classes have no type parameters.
        let generic = home
            .bases
            .get(&local)
            .is_some_and(|bases| bases.iter().any(|base| base.contains('[')));
        if !generic {
            return Vec::new();
        }
        let open = vec![unknown(); 8];
        let names: Vec<String> = self
            .bound(class, &open)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        if names.is_empty() {
            return Vec::new();
        }
        let instance = Atom::Instance(class, Vec::new());
        let made = self.member(&instance, "__init__", place, 0);
        let mut types = Vec::new();
        let written: Vec<&str> = match made.as_deref() {
            Some([Atom::Function(id, _)]) => {
                let (home, _, local) = self.home(*id);
                home.parameters.get(&local).cloned().unwrap_or_default()
            }
            _ => home
                .order
                .get(&local)
                .into_iter()
                .flatten()
                .filter_map(|name| home.fields.get(&(local, *name))?.declared)
                .collect(),
        };
        for (text, value) in written.into_iter().zip(arguments) {
            let text = text.trim_matches(['<', '>']);
            self.solve(text, value, file, &mut types, place);
        }
        if types.is_empty() {
            return Vec::new();
        }
        names
            .into_iter()
            .map(|name| {
                let found = types.iter().find(|(known, _)| *known == name);
                found.map_or_else(unknown, |(_, value)| value.clone())
            })
            .collect()
    }

    /// Whether a value of this kind is one of a class: `Some(true)` for a subclass, `Some(false)`
    /// for one that the class can only be a subclass of.
    fn relates(&self, atom: &Atom, class: &Atom, place: &Place) -> Option<bool> {
        match (atom, class) {
            (Atom::Instance(own, known), Atom::Instance(other, _))
            | (Atom::Class(own, known), Atom::Class(other, _)) => {
                let above = |class: u32, known: &[Type], wanted: u32| {
                    let order = self.order(class, known, place).0;
                    order.iter().any(|(id, _)| *id == wanted)
                };
                if own == other || above(*own, known, *other) {
                    Some(true)
                } else {
                    above(*other, &[], *own).then_some(false)
                }
            }
            (Atom::Standard(own, _), Atom::Standard(other, _)) => {
                let list = |kind: &Standard| {
                    matches!(kind, Standard::Items | Standard::Tuple | Standard::Tuples)
                };
                (own == other || list(own) && list(other)).then_some(true)
            }
            (Atom::None, Atom::None) => Some(true),
            _ => None,
        }
    }

    /// What `isinstance(value, classes)` leaves of a value.
    fn checked(&self, value: Type, classes: Type, place: &Place) -> Type {
        let mut kept = Type::new();
        let mut open = Type::new();
        for class in classes {
            let mut found = false;
            for atom in &value {
                match self.relates(atom, &class, place) {
                    Some(true) => add(&mut kept, vec![atom.clone()]),
                    Some(false) => add(&mut kept, vec![class.clone()]),
                    None => continue,
                }
                found = true;
            }
            if !found {
                add(&mut open, vec![class]);
            }
        }
        let whole = is_known(&value) && !value.iter().any(is_outside);
        if kept.is_empty() || !whole {
            add(&mut kept, open);
        }
        kept
    }

    /// What is left of a value that has none of these classes.
    fn without(&self, value: Type, classes: &Type, place: &Place) -> Type {
        // `list` and `Sequence` read the same here, a tuple is no list.
        let sure = |atom: &Atom, class: &Atom| {
            let tuple =
                |atom: &Atom| matches!(atom, Atom::Standard(Standard::Tuple | Standard::Tuples, _));
            tuple(atom) == tuple(class) && self.relates(atom, class, place) == Some(true)
        };
        let left: Type = value
            .into_iter()
            .filter(|atom| !classes.iter().any(|class| sure(atom, class)))
            .collect();
        if left.is_empty() { unknown() } else { left }
    }

    /// `row + other` by the method `__add__`; a list stays one.
    fn computed(&self, value: &Type, method: &str, place: &Place) -> Type {
        let mut all = Type::new();
        for atom in value {
            let found = match atom {
                Atom::Instance(..) => self
                    .special_result(atom, method, place)
                    .unwrap_or_else(unknown),
                Atom::Standard(Standard::Items | Standard::Tuples | Standard::Mapping, _) => {
                    vec![atom.clone()]
                }
                Atom::External | Atom::Library => vec![atom.clone()],
                _ => unknown(),
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    /// The field at a place of `case Row(first, second)`.
    fn matched(&self, value: &Type, place_of: &str, place: &Place) -> Type {
        let mut all = Type::new();
        for atom in value {
            let found = place_of
                .parse()
                .ok()
                .and_then(|at: usize| self.field_at(atom, at, place));
            add(&mut all, found.unwrap_or_else(unknown));
        }
        if all.is_empty() { unknown() } else { all }
    }

    /// The declared field at a place of a class, in the order of its declaration.
    fn field_at(&self, atom: &Atom, at: usize, place: &Place) -> Option<Type> {
        let Atom::Instance(class, _) = atom else {
            return None;
        };
        let (home, _, local) = self.home(*class);
        let name = home.order.get(&local)?.get(at)?;
        self.member(atom, name, place, 0)
    }

    /// Whether a class is made by `NamedTuple` or `TypedDict`.
    fn is_made_by(&self, atom: &Atom, form: &str) -> bool {
        let Atom::Instance(class, _) = atom else {
            return false;
        };
        let (home, _, local) = self.home(*class);
        home.bases.get(&local).is_some_and(|bases| {
            bases
                .iter()
                .any(|base| type_head(base.trim_matches(['<', '>'])) == form)
        })
    }

    /// The value of a parameter of a lambda, `c0_1` for the second one of the lambda that is the
    /// first argument of the function, `kkey_0` for one given by name.
    fn lambda_takes(&self, callee: &Type, step: &str, place: &Place) -> Type {
        let Some((argument, parameter)) = step[1..].rsplit_once('_') else {
            return unknown();
        };
        let Ok(parameter) = parameter.parse::<usize>() else {
            return unknown();
        };
        let mut all = Type::new();
        for atom in callee {
            let made;
            let function = match atom {
                Atom::Class(class, known) => {
                    let instance = Atom::Instance(*class, known.clone());
                    made = self.member(&instance, "__init__", place, 0);
                    match made.as_deref() {
                        Some([function]) => function,
                        _ => continue,
                    }
                }
                atom => atom,
            };
            if let Atom::Function(id, receiver) = function {
                let found =
                    self.callback_takes(*id, receiver.as_deref(), argument, parameter, place);
                add(&mut all, found.unwrap_or_else(unknown));
            }
        }
        if all.is_empty() { unknown() } else { all }
    }

    fn callback_takes(
        &self,
        id: u32,
        receiver: Option<&Atom>,
        argument: &str,
        parameter: usize,
        place: &Place,
    ) -> Option<Type> {
        let (home, file, local) = self.home(id);
        let written = home.parameters.get(&local)?;
        let at = match argument.parse::<usize>() {
            Ok(at) => at,
            Err(_) => {
                let signature = self.symbol(id).signature.as_str();
                let (_, inner) = signature.split_once('(')?;
                let inner = inner.rsplit_once(')').map_or(inner, |(inner, _)| inner);
                split(inner, b',')
                    .into_iter()
                    .map(|part| part.split([':', '=']).next().unwrap_or(part).trim())
                    .filter(|name| !matches!(*name, "self" | "cls" | "*" | "/"))
                    .position(|name| name == argument)?
            }
        };
        let text = written.get(at)?;
        // `Callable[[list[Row], int], None]`
        let list = &text[text.find("Callable[[")? + "Callable[".len()..];
        let written = *split(list.get(1..closing(list)?)?, b',').get(parameter)?;
        let mut types = Vec::new();
        let owner = self.symbol(id).parent;
        if owner != NONE
            && let Some(Atom::Instance(class, known) | Atom::Class(class, known)) = receiver
        {
            let order = self.order(*class, known, place).0;
            if let Some((_, known)) = order.iter().find(|(id, _)| *id == owner) {
                types = self.bound(owner, known);
            }
        }
        Some(self.annotation(
            written,
            &Place {
                file,
                scope: Some(local),
                byte: None,
                receiver,
                types: &types,
                called: None,
                depth: place.depth,
            },
        ))
    }

    /// The attribute `name` of an instance or class.
    fn member(&self, receiver: &Atom, name: &str, place: &Place, skip: usize) -> Option<Type> {
        let place = &self.deeper(place)?;
        let (class, arguments, instance) = match receiver {
            Atom::Instance(class, arguments) => (*class, arguments, true),
            Atom::Class(class, arguments) => (*class, arguments, false),
            _ => return None,
        };
        let index = self.index;
        let (order, outside) = self.order(class, arguments, place);
        let mut partial = None;
        for (owner, arguments) in order.iter().skip(skip) {
            let (home, file, local) = self.home(*owner);
            let types = self.bound(*owner, arguments);
            let mut members = index.members_direct(*owner, name);
            members.retain(|id| self.symbol(*id).kind != SymKind::Const);
            if let Some(&member) = members.iter().max_by_key(|id| self.symbol(**id).line) {
                let symbol = self.symbol(member);
                if symbol.kind.is_type() {
                    return Some(vec![Atom::Class(member, Vec::new())]);
                }
                let base = index.base[file as usize];
                let getter = members
                    .iter()
                    .copied()
                    .find(|id| home.getters.contains(&(id - base)));
                if let Some(getter) = getter {
                    return Some(if instance {
                        self.result(getter, Some(receiver), &[], place)
                    } else {
                        vec![Atom::External]
                    });
                }
                let static_method = symbol.signature.contains("@staticmethod");
                let bound = (!static_method).then(|| Box::new(receiver.clone()));
                let value = self.function(member, bound.clone(), place);
                if !instance || matches!(value.as_slice(), [Atom::Function(..)]) {
                    return Some(value);
                }
                let given = self.described(value, receiver, instance, place);
                // What `__get__` gives back is mostly what the function gives.
                return Some(if is_known(&given) && !given.iter().any(is_outside) {
                    given
                } else {
                    self.result(member, bound.as_deref(), &[], place)
                });
            }
            let Some(held) = home.fields.get(&(local, name)) else {
                continue;
            };
            let here = Place {
                file,
                scope: Some(local),
                byte: None,
                receiver: Some(receiver),
                types: &types,
                called: None,
                depth: place.depth,
            };
            let value = self.described(self.held(held, &here), receiver, instance, place);
            // `RED = 1` in an enumeration is one of its values.
            if !instance && held.declared.is_none() && self.is_enumeration(*owner, place) {
                return Some(vec![Atom::Instance(class, Vec::new())]);
            }
            // `self.disk = None` leaves what a class above declares.
            if is_known(&value) && value != [Atom::None] {
                return Some(value);
            }
            partial.get_or_insert(value);
        }
        // `items` of `class Rows(dict[str, Row])`
        let inherited: Type = outside
            .iter()
            .filter(|_| instance)
            .filter_map(|atom| match atom {
                Atom::Standard(kind, _) => {
                    let method = standard_method(*kind, name)?;
                    Some(Atom::Method(Box::new(atom.clone()), method))
                }
                _ => None,
            })
            .collect();
        if !inherited.is_empty() {
            return Some(inherited);
        }
        partial.or_else(|| {
            (!outside.is_empty()).then(|| {
                if outside.contains(&Atom::Unknown) {
                    unknown()
                } else if outside.contains(&Atom::External) {
                    vec![Atom::External]
                } else {
                    vec![Atom::Library]
                }
            })
        })
    }

    /// The method `__get__` of a class or of one above it.
    fn getter_of(&self, class: u32, place: &Place) -> Option<u32> {
        self.index.by_name.get("__get__")?;
        let left = self.steps.get();
        let order = self.order(class, &[], place).0;
        self.steps.set(left);
        order.iter().find_map(|(owner, _)| {
            let found = self.index.members_direct(*owner, "__get__");
            found.iter().copied().max_by_key(|id| self.symbol(*id).line)
        })
    }

    /// A class attribute with `__get__` gives what that returns.
    fn described(&self, value: Type, receiver: &Atom, instance: bool, place: &Place) -> Type {
        if !instance {
            return value;
        }
        let mut all = Type::new();
        for atom in value {
            let getter = match &atom {
                Atom::Instance(class, _) => self.getter_of(*class, place),
                _ => None,
            };
            let Some(getter) = getter else {
                add(&mut all, vec![atom]);
                continue;
            };
            let arguments = [vec![receiver.clone()]];
            let mut given = self.result(getter, Some(&atom), &arguments, place);
            // `if instance is None: return self`
            given.retain(|other| *other != atom);
            add(&mut all, given);
        }
        if all.is_empty() { unknown() } else { all }
    }

    fn is_enumeration(&self, class: u32, place: &Place) -> bool {
        self.order(class, &[], place).0.iter().any(|(id, _)| {
            let (home, _, local) = self.home(*id);
            home.bases.get(&local).is_some_and(|bases| {
                bases.iter().any(|base| {
                    matches!(
                        base.trim_matches(['<', '>']).rsplit('.').next(),
                        Some("Enum" | "IntEnum" | "StrEnum" | "Flag" | "IntFlag")
                    )
                })
            })
        })
    }

    fn attribute(&self, value: &Type, name: &str, place: &Place) -> Type {
        let mut all = Type::new();
        for atom in value {
            let found = match atom {
                Atom::Instance(class, known) if name == "__class__" => {
                    vec![Atom::Class(*class, known.clone())]
                }
                Atom::Instance(..) | Atom::Class(..) => {
                    self.member(atom, name, place, 0).unwrap_or_else(unknown)
                }
                // The module `copy` has the name of its function.
                Atom::Known(_) => self.outside(name),
                Atom::Super(class, receiver) => {
                    let skip = match &**receiver {
                        Atom::Instance(own, arguments) | Atom::Class(own, arguments) => {
                            let order = self.order(*own, arguments, place).0;
                            order.iter().position(|(id, _)| id == class)
                        }
                        _ => None,
                    };
                    let found = self.member(receiver, name, place, skip.map_or(1, |at| at + 1));
                    match found {
                        Some(found) if is_known(&found) && !found.iter().all(is_outside) => found,
                        _ if name == "__new__" => self.outside(name),
                        found => found.unwrap_or_else(unknown),
                    }
                }
                Atom::Module(module) => self
                    .module_value(*module, name, place)
                    .unwrap_or_else(unknown),
                Atom::Standard(kind, _) => vec![match standard_method(*kind, name) {
                    Some(method) => Atom::Method(Box::new(atom.clone()), method),
                    None => Atom::Library,
                }],
                Atom::External => self.outside_of(name, false),
                Atom::Library => self.outside_of(name, true),
                Atom::None => continue,
                Atom::Unknown => unknown(),
                _ => vec![Atom::External],
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    // ------------------------------------------------------------------ calls

    fn call(&self, callee: &Type, arguments: &[Type], place: &Place) -> Type {
        let mut all = Type::new();
        for atom in callee {
            let found = match atom {
                Atom::Class(class, known) => {
                    let known = if known.is_empty() && !arguments.is_empty() {
                        self.made_with(*class, arguments, place)
                    } else {
                        known.clone()
                    };
                    // Most classes have no such method: looking for it costs the value nothing.
                    let left = self.steps.get();
                    self.made_by_new(atom, arguments, place).unwrap_or_else(|| {
                        self.steps.set(left);
                        vec![Atom::Instance(*class, known)]
                    })
                }
                Atom::Function(id, receiver) => match arguments.first().map(Vec::as_slice) {
                    // `Base.__new__(cls, size)` names the class to make.
                    Some([class @ Atom::Class(..)]) if *self.symbol(*id).name == *"__new__" => {
                        self.result(*id, Some(class), &arguments[1..], place)
                    }
                    _ => self.result(*id, receiver.as_deref(), arguments, place),
                },
                Atom::StandardClass(kind, known) => {
                    self.standard_made(*kind, known, arguments, place)
                }
                Atom::Instance(..) => match self.member(atom, "__call__", place, 0) {
                    Some(called) if called != *callee => self.call(&called, arguments, place),
                    _ => unknown(),
                },
                Atom::Standard(Standard::Callable, result) => {
                    result.first().cloned().unwrap_or_else(unknown)
                }
                Atom::Method(receiver, method) => self.applied(*method, receiver, arguments, place),
                Atom::Known(known) => self.known_result(*known, arguments, place),
                Atom::None => continue,
                Atom::External => vec![Atom::External],
                Atom::Library | Atom::Standard(..) => vec![Atom::Library],
                Atom::Module(_) | Atom::Super(..) | Atom::Unknown => unknown(),
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    /// What `__new__` of a class makes where that names other classes.
    fn made_by_new(&self, class: &Atom, arguments: &[Type], place: &Place) -> Option<Type> {
        self.index.by_name.get("__new__")?;
        let Atom::Class(id, known) = class else {
            return None;
        };
        let order = self.order(*id, known, place).0;
        let maker = order.iter().find_map(|(owner, _)| {
            let found = self.index.members_direct(*owner, "__new__");
            found.iter().copied().max_by_key(|id| self.symbol(*id).line)
        })?;
        let (home, _, local) = self.home(maker);
        // `object.__new__(cls)` makes an object of the class itself.
        if home.results.get(&local)?.contains("__new__(@cls") {
            return None;
        }
        let mut made = self.result(maker, Some(class), arguments, place);
        made.retain(|atom| *atom != Atom::None);
        let objects =
            !made.is_empty() && made.iter().all(|atom| matches!(atom, Atom::Instance(..)));
        objects.then_some(made)
    }

    /// What a function gives back when it is called on `receiver`.
    fn result(&self, id: u32, receiver: Option<&Atom>, arguments: &[Type], place: &Place) -> Type {
        let value = self.stated_result(id, receiver, arguments, place);
        if is_known(&value) && !value.iter().any(is_outside) {
            return value;
        }
        // `def build(kind: Any) -> Any` behind the `@overload` signatures that say more.
        let symbol = self.symbol(id);
        let first = self.index.base[symbol.file as usize];
        let mut stubs: Ids = (first..id)
            .rev()
            .take_while(|&stub| {
                let other = self.symbol(stub);
                other.name == symbol.name
                    && other.parent == symbol.parent
                    && other.flags & FLAG_DECLARATION != 0
            })
            .collect();
        stubs.reverse();
        let mut all = Type::new();
        for stub in stubs {
            let mut stated = self.stated_result(stub, receiver, arguments, place);
            stated.retain(|atom| *atom != Atom::Unknown && !is_outside(atom));
            let solved = !stated.is_empty();
            add(&mut all, stated);
            // A result that follows from the arguments proves that this signature fits.
            let (home, file, local) = self.home(stub);
            let text = home.results.get(&local).copied().unwrap_or_default();
            if solved && self.is_type_parameter(file, text.trim_matches(['<', '>'])) {
                break;
            }
        }
        if !all.is_empty() {
            return all;
        }
        if symbol.flags & facts::FLAG_PYTHON_ABSTRACT_STUB != 0 && symbol.parent != NONE {
            return self
                .implemented_result(id, arguments, place)
                .unwrap_or(value);
        }
        value
    }

    /// What the methods give back that stand in for one that only raises `NotImplementedError`.
    fn implemented_result(&self, id: u32, arguments: &[Type], place: &Place) -> Option<Type> {
        let place = &self.deeper(place)?;
        let stub = self.symbol(id);
        let name = stub.name.as_str();
        let found =
            self.index
                .python_stub_implementations(stub.parent, name, facts::NO_ARITY, false)?;
        let mut all = Type::new();
        for method in found {
            let own = Atom::Instance(self.symbol(method).parent, Vec::new());
            add(
                &mut all,
                self.stated_result(method, Some(&own), arguments, place),
            );
        }
        (!all.is_empty()).then_some(all)
    }

    fn stated_result(
        &self,
        id: u32,
        receiver: Option<&Atom>,
        arguments: &[Type],
        place: &Place,
    ) -> Type {
        let Some(place) = self.deeper(place) else {
            return unknown();
        };
        let (home, file, local) = self.home(id);
        let Some(text) = home.results.get(&local) else {
            return unknown();
        };
        let owner = self.symbol(id).parent;
        let mut types = Vec::new();
        if owner != NONE
            && self.symbol(owner).kind.is_type()
            && let Some(Atom::Instance(class, known) | Atom::Class(class, known)) = receiver
        {
            let order = self.order(*class, known, &place).0;
            if let Some((_, known)) = order.iter().find(|(id, _)| *id == owner) {
                types = self.bound(owner, known);
            }
        }
        if let Some(parameters) = home.parameters.get(&local) {
            // `def set(self: T) -> T` and `def first(items: list[T]) -> T`.
            let receiver = receiver.map(|receiver| match receiver {
                Atom::Class(class, known) => vec![Atom::Class(*class, known.clone())],
                receiver => vec![receiver.clone()],
            });
            let given = receiver.iter().chain(arguments);
            for (parameter, value) in parameters.iter().zip(given) {
                self.solve(
                    parameter.trim_matches(['<', '>']),
                    value,
                    file,
                    &mut types,
                    &place,
                );
            }
        }
        self.value(
            text,
            &Place {
                file,
                scope: Some(local),
                byte: None,
                receiver,
                types: &types,
                called: Some((id, arguments)),
                depth: place.depth,
            },
        )
    }

    /// Binds the type parameters inside an annotation to what stands there in the argument:
    /// `T`, `type[T]`, `Iterable[T]`, `Callable[..., T]`, `T | None`.
    fn solve(
        &self,
        annotation: &str,
        value: &Type,
        file: u32,
        types: &mut Vec<(String, Type)>,
        place: &Place,
    ) {
        if !is_known(value) {
            return;
        }
        let alternatives = split(annotation, b'|');
        if alternatives.len() > 1 {
            for part in alternatives.into_iter().filter(|part| *part != "None") {
                self.solve(part, value, file, types, place);
            }
            return;
        }
        let Some((head, rest)) = annotation.split_once('[') else {
            if is_identifier(annotation)
                && self.is_type_parameter(file, annotation)
                && !types.iter().any(|(known, _)| known == annotation)
            {
                types.push((annotation.to_owned(), value.clone()));
            }
            return;
        };
        let arguments = split(rest.strip_suffix(']').unwrap_or(rest), b',');
        let name = type_head(head);
        let mut inner = |index: usize, value: Type| {
            if let Some(part) = arguments.get(index) {
                self.solve(part, &value, file, types, place);
            }
        };
        match (name, standard_type(name)) {
            ("type" | "Type", _) => {
                let made = value.iter().map(|atom| match atom {
                    Atom::Class(id, known) => Atom::Instance(*id, known.clone()),
                    _ => Atom::Unknown,
                });
                inner(0, made.collect());
            }
            ("Optional", _) => inner(0, value.clone()),
            (_, Some(Standard::Callable)) => {
                let result = self.call(value, &[], place);
                inner(arguments.len().saturating_sub(1), result);
            }
            (_, Some(Standard::Items)) => inner(0, self.items(value, false, place)),
            (_, Some(Standard::Awaitable)) => {
                let result = self.awaited(value, place);
                inner(arguments.len().saturating_sub(1), result);
            }
            (_, Some(Standard::Mapping)) => {
                inner(0, self.items(value, false, place));
                inner(1, self.element(value, "", place));
            }
            _ => {
                let given = self.class_arguments(head, arguments.len(), value, file, place);
                for (index, value) in given.into_iter().enumerate() {
                    inner(index, value);
                }
            }
        }
    }

    /// What a value gives the type parameters of a class of the root: the arguments of that base
    /// class or, for a protocol, the results of the methods with its names.
    fn class_arguments(
        &self,
        head: &str,
        count: usize,
        value: &Type,
        file: u32,
        place: &Place,
    ) -> Vec<Type> {
        let here = Place::of_module(file, place.depth);
        let named = self.annotation(head, &here);
        let [Atom::Instance(class, _)] = named.as_slice() else {
            return Vec::new();
        };
        let mut given = vec![Type::new(); count];
        let parameters = self.bound(*class, &given);
        let (home, home_file, _) = self.home(*class);
        let base = self.index.base[home_file as usize];
        for atom in value {
            let (Atom::Instance(own, known) | Atom::Class(own, known)) = atom else {
                continue;
            };
            let order = self.order(*own, known, place).0;
            if let Some((_, known)) = order.iter().find(|(id, _)| id == class) {
                for (all, known) in given.iter_mut().zip(known) {
                    add(all, known.clone());
                }
                continue;
            }
            let mut results: Vec<_> = home.results.iter().collect();
            results.sort_unstable();
            for (&local, text) in results {
                let method = self.symbol(base + local);
                if method.parent != *class {
                    continue;
                }
                let Some(member) = self.member(atom, method.name.as_str(), place, 0) else {
                    continue;
                };
                let result = self.call(&member, &[], place);
                let mut types = Vec::new();
                let annotation = text.trim_matches(['<', '>']);
                self.solve(annotation, &result, home_file, &mut types, place);
                for ((name, _), all) in parameters.iter().zip(&mut given) {
                    let solved = types.iter().find(|(known, _)| known == name);
                    if let Some((_, value)) = solved {
                        add(all, value.clone());
                    }
                }
            }
        }
        given
    }

    /// `list(disks)`, `dict(pairs)`, `list[Disk]()`.
    fn standard_made(
        &self,
        kind: Standard,
        known: &[Type],
        arguments: &[Type],
        place: &Place,
    ) -> Type {
        if !known.is_empty() {
            return vec![Atom::Standard(kind, known.to_vec())];
        }
        let Some(first) = arguments.first() else {
            return vec![Atom::Standard(kind, Vec::new())];
        };
        match kind {
            Standard::Items => {
                vec![Atom::Standard(kind, vec![self.items(first, false, place)])]
            }
            Standard::Tuple => vec![Atom::Standard(
                Standard::Tuples,
                vec![self.items(first, false, place)],
            )],
            Standard::Mapping => {
                let mut all = Type::new();
                for atom in first.iter().filter(|atom| **atom != Atom::None) {
                    let made = match atom {
                        Atom::Standard(Standard::Mapping, known) => known.clone(),
                        // `defaultdict(Disk)` makes what is missing.
                        Atom::Class(..) | Atom::StandardClass(..) | Atom::Function(..) => {
                            vec![unknown(), self.call(&vec![atom.clone()], &[], place)]
                        }
                        // `dict(pairs)`
                        _ => {
                            let pair = self.items(&vec![atom.clone()], false, place);
                            vec![self.part(&pair, "0", place), self.part(&pair, "1", place)]
                        }
                    };
                    add(&mut all, vec![Atom::Standard(kind, made)]);
                }
                if all.is_empty() { unknown() } else { all }
            }
            _ => vec![Atom::External],
        }
    }

    fn known_result(&self, known: Known, arguments: &[Type], place: &Place) -> Type {
        let first = || arguments.first().cloned().unwrap_or_else(unknown);
        let second = || arguments.get(1).cloned().unwrap_or_else(unknown);
        let items = |value: Type| vec![Atom::Standard(Standard::Items, vec![value])];
        match known {
            // `max(one, other)` against `max(all)`.
            Known::Largest if arguments.len() > 1 => {
                let mut all = first();
                add(&mut all, second());
                all
            }
            Known::First | Known::Largest => {
                let mut all = self.items(&first(), false, place);
                // `next(disks, disk)` also gives its default.
                if let Some(default) = arguments.get(1) {
                    add(&mut all, default.clone());
                }
                all
            }
            Known::Iterate => items(self.items(&first(), false, place)),
            Known::Enumerate => {
                let item = self.items(&first(), false, place);
                let number = vec![Atom::Library];
                items(vec![Atom::Standard(Standard::Tuple, vec![number, item])])
            }
            Known::Zip => {
                let parts = arguments
                    .iter()
                    .map(|value| self.items(value, false, place))
                    .collect();
                items(vec![Atom::Standard(Standard::Tuple, parts)])
            }
            Known::Filter => items(self.items(&second(), false, place)),
            Known::Map => {
                let item = self.items(&second(), false, place);
                items(self.call(&first(), &[item], place))
            }
            Known::Cast => first()
                .into_iter()
                .map(|atom| match atom {
                    Atom::Class(class, known) => Atom::Instance(class, known),
                    Atom::StandardClass(kind, known) => Atom::Standard(kind, known),
                    atom => atom,
                })
                .collect(),
            Known::Same => first(),
            Known::Memo => match first().as_slice() {
                [Atom::Function(..)] => first(),
                _ => vec![Atom::Known(Known::Same)],
            },
            Known::Second => self.items(&second(), false, place),
            Known::Flatten => {
                let list = self.items(&first(), false, place);
                items(self.items(&list, false, place))
            }
            Known::Group => {
                let item = self.items(&first(), false, place);
                items(vec![Atom::Standard(
                    Standard::Tuple,
                    vec![unknown(), items(item)],
                )])
            }
            Known::Manager => vec![Atom::Standard(Standard::Manager, vec![first()])],
            Known::Started => {
                let given = arguments.get(1..).unwrap_or_default();
                let result = self.call(&first(), given, place);
                vec![Atom::Standard(Standard::Awaitable, vec![result])]
            }
            Known::Type => first()
                .into_iter()
                .map(|atom| match atom {
                    Atom::Instance(class, known) => Atom::Class(class, known),
                    Atom::Standard(kind, known) => Atom::StandardClass(kind, known),
                    atom => atom,
                })
                .collect(),
            Known::Awaited => self.awaited(&first(), place),
            Known::Super => {
                let Some(class) = self.enclosing_class(place) else {
                    return unknown();
                };
                let receiver = match place.receiver {
                    Some(receiver) => receiver.clone(),
                    None => Atom::Instance(class, Vec::new()),
                };
                vec![Atom::Super(class, Box::new(receiver))]
            }
            Known::Entries | Known::Item | Known::Keys | Known::Values => unknown(),
        }
    }

    /// The result of a method of a standard type.
    fn applied(&self, method: Known, receiver: &Atom, arguments: &[Type], place: &Place) -> Type {
        let Atom::Standard(kind, known) = receiver else {
            return unknown();
        };
        let argument = |at: usize| known.get(at).cloned().unwrap_or_else(unknown);
        let items = |value: Type| vec![Atom::Standard(Standard::Items, vec![value])];
        match method {
            Known::Item => {
                let mut value = argument(usize::from(*kind == Standard::Mapping));
                // `disks.get(name, disk)` also gives its default.
                if let Some(default) = arguments.get(1) {
                    add(&mut value, default.clone());
                }
                value
            }
            Known::Values => items(argument(1)),
            Known::Keys => items(argument(0)),
            Known::Entries => items(vec![Atom::Standard(
                Standard::Tuple,
                vec![argument(0), argument(1)],
            )]),
            Known::Same => vec![receiver.clone()],
            Known::Awaited => self.awaited(&vec![receiver.clone()], place),
            _ => unknown(),
        }
    }

    // ------------------------------------------------------------------ steps

    /// Calls the method `name` of an instance without arguments.
    fn special_result(&self, atom: &Atom, name: &str, place: &Place) -> Option<Type> {
        let method = self.member(atom, name, place, 0)?;
        method
            .iter()
            .any(|atom| matches!(atom, Atom::Function(..)))
            .then(|| self.call(&method, &[], place))
    }

    /// The standard types that a class extends: `class Headers(dict[str, Disk])`.
    fn standard_bases(&self, atom: &Atom, place: &Place) -> Type {
        match atom {
            Atom::Instance(class, known) => {
                let mut outside = self.order(*class, known, place).1;
                outside.retain(|atom| matches!(atom, Atom::Standard(..)));
                outside
            }
            _ => Type::new(),
        }
    }

    /// An item of a loop over the value.
    fn items(&self, value: &Type, asynchronous: bool, place: &Place) -> Type {
        let Some(place) = &self.deeper(place) else {
            return unknown();
        };
        let mut all = Type::new();
        for atom in value {
            let found = match atom {
                Atom::Standard(Standard::Items | Standard::Tuples | Standard::Mapping, known) => {
                    known.first().cloned().unwrap_or_else(unknown)
                }
                Atom::Standard(Standard::Tuple, known) => {
                    let mut parts = Type::new();
                    for part in known {
                        add(&mut parts, part.clone());
                    }
                    parts
                }
                Atom::Instance(class, _) if self.is_made_by(atom, "NamedTuple") => {
                    let (home, _, local) = self.home(*class);
                    let mut parts = Type::new();
                    for at in 0..home.order.get(&local).map_or(0, Vec::len) {
                        let part = self.field_at(atom, at, place);
                        add(&mut parts, part.unwrap_or_else(unknown));
                    }
                    parts
                }
                Atom::Instance(..) => {
                    let (iterate, next) = if asynchronous {
                        ("__aiter__", "__anext__")
                    } else {
                        ("__iter__", "__next__")
                    };
                    let step = |atom: &Atom| {
                        let item = self.special_result(atom, next, place)?;
                        Some(if asynchronous {
                            self.awaited(&item, place)
                        } else {
                            item
                        })
                    };
                    if let Some(iterator) = self.special_result(atom, iterate, place) {
                        let mut items = Type::new();
                        for made in &iterator {
                            let item = match made {
                                Atom::Instance(..) => step(made).unwrap_or_else(unknown),
                                made => self.items(&vec![made.clone()], asynchronous, place),
                            };
                            add(&mut items, item);
                        }
                        items
                    } else {
                        let item = self.special_result(atom, "__getitem__", place);
                        let bases = self.standard_bases(atom, place);
                        match item {
                            Some(item) if is_known(&item) && !item.iter().any(is_outside) => item,
                            // `class Rows(Sequence[Row])` says more than its method.
                            _ if !bases.is_empty() => self.items(&bases, asynchronous, place),
                            item => item.unwrap_or_else(unknown),
                        }
                    }
                }
                Atom::Class(class, _) if self.is_enumeration(*class, place) => {
                    vec![Atom::Instance(*class, Vec::new())]
                }
                Atom::External | Atom::Library => vec![atom.clone()],
                Atom::None => continue,
                _ => unknown(),
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    /// `value[0]`, `value[key]` and `value[1:]`.
    fn element(&self, value: &Type, index: &str, place: &Place) -> Type {
        let Some(place) = &self.deeper(place) else {
            return unknown();
        };
        let mut all = Type::new();
        for atom in value {
            let found = match atom {
                Atom::Standard(..) if index == ":" => vec![atom.clone()],
                Atom::Standard(Standard::Items | Standard::Tuples, known) => {
                    known.first().cloned().unwrap_or_else(unknown)
                }
                Atom::Standard(Standard::Mapping, known) => {
                    known.get(1).cloned().unwrap_or_else(unknown)
                }
                Atom::Standard(Standard::Tuple, known) => match index.parse::<usize>() {
                    Ok(at) => known.get(at).cloned().unwrap_or_else(unknown),
                    Err(_) => self.items(&vec![atom.clone()], false, place),
                },
                Atom::Instance(..) if self.is_made_by(atom, "TypedDict") => {
                    let name = index.trim_matches('"');
                    self.member(atom, name, place, 0).unwrap_or_else(unknown)
                }
                Atom::Instance(..) if self.is_made_by(atom, "NamedTuple") => index
                    .parse()
                    .ok()
                    .and_then(|at| self.field_at(atom, at, place))
                    .unwrap_or_else(unknown),
                Atom::Instance(..) => match self.special_result(atom, "__getitem__", place) {
                    Some(item) => item,
                    None => {
                        let bases = self.standard_bases(atom, place);
                        if bases.is_empty() {
                            unknown()
                        } else {
                            self.element(&bases, index, place)
                        }
                    }
                },
                Atom::Class(..) | Atom::StandardClass(..) => vec![atom.clone()],
                Atom::External | Atom::Library => vec![atom.clone()],
                Atom::None => continue,
                _ => unknown(),
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    /// Part `index` of an unpacked value.
    fn part(&self, value: &Type, index: &str, place: &Place) -> Type {
        let mut all = Type::new();
        for atom in value {
            let found = match (atom, index.parse::<usize>()) {
                (Atom::Standard(Standard::Tuple, known), Ok(at)) => {
                    known.get(at).cloned().unwrap_or_else(unknown)
                }
                (Atom::Instance(..), Ok(at)) if self.is_made_by(atom, "NamedTuple") => {
                    self.field_at(atom, at, place).unwrap_or_else(unknown)
                }
                _ => self.items(&vec![atom.clone()], false, place),
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    fn awaited(&self, value: &Type, place: &Place) -> Type {
        let mut all = Type::new();
        for atom in value {
            let found = match atom {
                Atom::Standard(Standard::Awaitable, known) => {
                    // `Coroutine[Any, Any, Disk]` gives its last argument.
                    known.last().cloned().unwrap_or_else(unknown)
                }
                Atom::Instance(class, known) => {
                    let bases = self.order(*class, known, place).1;
                    let waiting: Type = bases
                        .into_iter()
                        .filter(|atom| matches!(atom, Atom::Standard(Standard::Awaitable, _)))
                        .collect();
                    if waiting.is_empty() {
                        unknown()
                    } else {
                        self.awaited(&waiting, place)
                    }
                }
                Atom::External | Atom::Library => vec![atom.clone()],
                Atom::None => continue,
                _ => unknown(),
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    /// The target of `with value as target`.
    fn entered(&self, value: &Type, method: &str, place: &Place) -> Type {
        let mut all = Type::new();
        for atom in value {
            let found = match atom {
                Atom::Standard(Standard::Manager, known) => {
                    known.first().cloned().unwrap_or_else(unknown)
                }
                Atom::Instance(..) => self
                    .special_result(atom, method, place)
                    .unwrap_or_else(unknown),
                Atom::External | Atom::Library => vec![atom.clone()],
                Atom::None => continue,
                _ => unknown(),
            };
            add(&mut all, found);
        }
        if all.is_empty() { unknown() } else { all }
    }

    /// `__aenter__` of a class is awaited; a manager already gives its value.
    fn awaited_result(&self, value: &Type, entered: Type, place: &Place) -> Type {
        if value.iter().any(|atom| matches!(atom, Atom::Instance(..))) {
            self.awaited(&entered, place)
        } else {
            entered
        }
    }
}

/// Methods of standard types whose result leads on.
fn standard_method(kind: Standard, name: &str) -> Option<Known> {
    Some(match (kind, name) {
        (Standard::Mapping, "get" | "pop" | "setdefault") => Known::Item,
        (Standard::Mapping, "values") => Known::Values,
        (Standard::Mapping, "keys") => Known::Keys,
        (Standard::Mapping, "items") => Known::Entries,
        (Standard::Items, "get" | "pop" | "popleft" | "__next__" | "__anext__" | "send") => {
            Known::Item
        }
        (Standard::Items | Standard::Mapping, "copy" | "union" | "difference") => Known::Same,
        (Standard::Awaitable, "result") => Known::Awaited,
        _ => return None,
    })
}

/// The place of the bracket that closes the one a text starts with.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    text.bytes().position(|byte| {
        match byte {
            b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0
    })
}

/// `Generic` of `typing.Generic[T]`.
fn type_head(text: &str) -> &str {
    let path = text.split('[').next().unwrap_or(text);
    path.rsplit('.').next().unwrap_or(path)
}
