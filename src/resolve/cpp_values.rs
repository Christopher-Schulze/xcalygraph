//! Receivers of C++ calls that lead through smart pointers, containers, iterators, casts and
//! `auto`: `stores.find(id)->second->open()`. Types are followed as they are written; the parts
//! of the standard library that hand out what they hold are known here, everything else by the
//! declarations of the project (`src/extract/cpp_types.rs`).

use std::sync::OnceLock;

use super::cpp_spaces::{Spaces, Used};
use super::{
    Binding, Confidence, DepthGuard, HashMap, Ids, Imports, Index, NONE, Outcome, Ref,
    pick_members, receiver_call,
};
use crate::domain::facts::{
    CPP_ARROW, CPP_INITIALIZER, CPP_NAMED, CPP_PLAIN, CPP_USED_NAME, CPP_USED_SPACE, NO_ARITY,
    SourceIdentityKind, SymKind,
};
use crate::domain::filetype::FileType;

/// Types of the members of the classes in one file, and of the variables in its functions.
#[derive(Default)]
pub struct CppFile<'a> {
    fields: HashMap<(&'a str, &'a str), &'a str>,
    locals: HashMap<&'a str, Vec<Local<'a>>>,
    /// The arguments of calls by the byte of the name, with tabs between them.
    calls: HashMap<u32, &'a str>,
    /// Calls behind `->` on a name that is declared without a star.
    arrows: std::collections::HashSet<u32>,
    spaces: Spaces<'a>,
}

struct Local<'a> {
    start: u32,
    end: u32,
    /// A written type, `=value`, `*range` or either with the part that a pattern takes.
    written: &'a str,
}

/// A type as written in a file.
#[derive(Clone, Debug)]
struct Written {
    text: String,
    file: u32,
    /// The declaration around it, whose names it can use.
    scope: Option<u32>,
    /// The file of the call that is followed.
    home: u32,
}

/// Hands out what it points to with `->` and `*`.
const POINTERS: [&str; 5] = [
    "unique_ptr",
    "shared_ptr",
    "optional",
    "reference_wrapper",
    "atomic",
];
const LISTS: [&str; 14] = [
    "vector",
    "deque",
    "list",
    "forward_list",
    "array",
    "span",
    "set",
    "unordered_set",
    "multiset",
    "unordered_multiset",
    "queue",
    "stack",
    "priority_queue",
    "initializer_list",
];
const MAPS: [&str; 4] = ["map", "unordered_map", "multimap", "unordered_multimap"];
/// Name of the type this module gives iterators.
const ITERATOR: &str = "std::iterator";
/// Member functions of a pointer itself, called with a dot.
const OWN: [&str; 12] = [
    "get",
    "reset",
    "release",
    "swap",
    "use_count",
    "lock",
    "expired",
    "value",
    "value_or",
    "has_value",
    "load",
    "emplace",
];

impl<'a> CppFile<'a> {
    /// The innermost variable of the name that is visible at a byte.
    fn local(&self, name: &str, byte: u32) -> Option<&Local<'a>> {
        self.locals
            .get(name)?
            .iter()
            .filter(|local| local.start <= byte && byte < local.end)
            .max_by_key(|local| local.start)
    }

    fn read(index: &Index<'a>, file: u32) -> Self {
        let mut read = Self::default();
        let lines = |kind| {
            index
                .surface(file)
                .and_then(|surface| surface.source_identity(kind, 0))
                .unwrap_or_default()
                .lines()
        };
        for line in lines(SourceIdentityKind::CppFields) {
            let [owner, name, written] = line.split('\t').collect::<Vec<_>>()[..] else {
                continue;
            };
            let numbers = || written.split(',').filter_map(|number| number.parse().ok());
            match owner {
                CPP_NAMED => read.spaces.named.push((name, numbers().collect())),
                CPP_USED_SPACE | CPP_USED_NAME => {
                    let mut lines = numbers();
                    if let (Some(first), Some(last)) = (lines.next(), lines.next()) {
                        read.spaces.used.push(Used {
                            path: name,
                            whole: owner == CPP_USED_SPACE,
                            first,
                            last,
                        });
                    }
                }
                _ => {
                    read.fields.insert((owner, name), written);
                }
            }
        }
        for line in lines(SourceIdentityKind::CppLocals) {
            if let [name, start, end, written] = line.split('\t').collect::<Vec<_>>().as_slice()
                && let (Ok(start), Ok(end)) = (start.parse(), end.parse())
            {
                if *name == CPP_ARROW {
                    read.arrows.insert(start);
                    continue;
                }
                let local = Local {
                    start,
                    end,
                    written,
                };
                read.locals.entry(name).or_default().push(local);
            }
        }
        for line in lines(SourceIdentityKind::CallArguments) {
            if let Some((byte, written)) = line.split_once('\t')
                && let Ok(byte) = byte.parse()
            {
                read.calls.insert(byte, written);
            }
        }
        read
    }
}

impl<'a> Index<'a> {
    pub(super) fn cpp_files(count: usize) -> Vec<OnceLock<CppFile<'a>>> {
        std::iter::repeat_with(OnceLock::new).take(count).collect()
    }

    fn cpp_file(&self, file: u32) -> &CppFile<'a> {
        self.cpp_files[file as usize].get_or_init(|| CppFile::read(self, file))
    }

    pub(super) fn cpp_spaces(&self, file: u32) -> &Spaces<'a> {
        &self.cpp_file(file).spaces
    }

    /// Whether the receiver is or starts with a variable whose full type is recorded.
    pub(super) fn cpp_known_local(&self, file: u32, reference: &Ref) -> bool {
        let Some(qualifier) = reference.qualifier.as_deref() else {
            return false;
        };
        let head = qualifier.trim_start_matches(['(', '*', '&', ' ']);
        if self.file_type(file) != Some(FileType::Cpp) || reference.name.starts_with("operator") {
            return false;
        }
        self.cpp_file(file).arrows.contains(&reference.byte)
            || self
                .cpp_file(file)
                .local(&head[..path_end(head)], reference.byte)
                .is_some_and(|local| {
                    !local.written.starts_with(CPP_PLAIN) || qualifier.contains('[')
                })
    }

    /// The members a call reaches through the written type of its receiver.
    pub(super) fn cpp_call(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Outcome> {
        if self.file_type(file) != Some(FileType::Cpp) {
            return None;
        }
        let evaluator = Evaluator {
            index: self,
            file,
            imports,
            reference,
        };
        let name = reference.name.as_str();
        // `a = b` of a pointer or a deleted operator is no call; other rules tell them apart.
        if name.starts_with("operator") {
            return None;
        }
        if reference.qualifier.as_deref() == Some(CPP_INITIALIZER) {
            return self.cpp_initialized(file, reference);
        }
        let Some(qualifier) = reference.qualifier.as_deref() else {
            // `key(3)` with `Key key`: the call operator.
            let held = evaluator.variable(name)?;
            let types = self.cpp_objects(&held)?;
            return self.cpp_members(&types, "operator()", reference.arity);
        };
        let receiver = evaluator.expression(qualifier)?;
        let mut object = self.cpp_alias(receiver);
        // The reference does not tell `p->reset()` from `p.reset()`: the names of the pointer
        // itself are its own.
        while let Some(inner) = pointed(&object.text) {
            if OWN.contains(&name) && !object.text.ends_with('*') {
                return None;
            }
            object = self.cpp_alias(Written {
                text: inner,
                ..object
            });
        }
        let types = self.cpp_objects(&object)?;
        let held = || {
            // `held->open()` of a class with `operator->`
            let inner = self.cpp_member(&object, "operator->", true)?;
            let inner = self.cpp_alias(Written {
                text: inner.text.trim_end_matches('*').trim_end().to_owned(),
                ..inner
            });
            self.cpp_members(&self.cpp_objects(&inner)?, name, reference.arity)
        };
        if self.cpp_file(file).arrows.contains(&reference.byte)
            && let Some(found) = held()
        {
            return Some(found);
        }
        self.cpp_members(&types, name, reference.arity)
            .or_else(held)
    }

    /// The overload whose parameters are the very classes of the arguments, where each other one
    /// asks for another class: `Compare(const Slice& a, const Slice& b)` for two slices.
    pub(super) fn cpp_overload(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        outcome: &Outcome,
    ) -> Option<Outcome> {
        if self.file_type(file) != Some(FileType::Cpp) {
            return None;
        }
        let Outcome::Targets(targets, confidence) = outcome else {
            return None;
        };
        let written = self.cpp_file(file).calls.get(&reference.byte).copied();
        let written = written.or_else(|| (reference.arity == 0).then_some(""))?;
        // A virtual call reaches a method of each class below.
        let mut owners: Vec<String> = Vec::new();
        for &(target, _) in targets {
            let owner = Self::normalized_owner(&self.owner_name(target));
            if owner.is_empty() && targets.len() < 2 {
                return None;
            }
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        let mut kept = super::Targets::new();
        let mut decided = false;
        let alone = owners.len() == 1;
        for owner in owners {
            let own = |id: u32| Self::normalized_owner(&self.owner_name(id)) == owner;
            let of_owner = targets.iter().copied().filter(|&(id, _)| own(id));
            let group: super::Targets = of_owner.collect();
            // The one class of the receiver is as sure as before the choice.
            let sure = match alone {
                true => *confidence,
                false => group.iter().map(|&(_, sure)| sure).max()?,
            };
            let chosen = self.cpp_chosen(file, imports, reference, written, group[0].0, &owner);
            let fitting = || {
                let all: Ids = group.iter().map(|&(id, _)| id).collect();
                self.cpp_fitting(file, imports, reference, written, &all)
            };
            let chosen = chosen.or_else(fitting);
            match chosen.map(|found| pick_members(self, found, sure, NO_ARITY)) {
                Some(Outcome::Targets(found, _)) => {
                    decided = true;
                    kept.extend(found);
                }
                _ => kept.extend(group),
            }
        }
        decided.then_some(Outcome::Targets(kept, *confidence))
    }

    /// The overloads that take the arguments, by their number and what is known of each: a text is
    /// no number, a number no function. Of those left the one that fits every argument at least as
    /// well as each other one and something better; of `T *next()` and `const T *next() const` the
    /// one for the receiver.
    fn cpp_fitting(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        written: &str,
        group: &[u32],
    ) -> Option<Ids> {
        let name = &self.symbols[*group.first()? as usize].name;
        let owner = Self::normalized_owner(&self.owner_name(group[0]));
        let candidates: Ids = if owner.is_empty() {
            group.into()
        } else {
            let mut own = self.cpp_methods(group[0], &owner);
            own.retain(|id| self.definition_of(*id).is_none());
            own
        };
        if candidates.len() < 2 || candidates.len() > OVERLOADS {
            return None;
        }
        let evaluator = Evaluator {
            index: self,
            file,
            imports,
            reference,
        };
        let given: Vec<Given> = if written.is_empty() {
            Vec::new()
        } else {
            let each = written.split('\t');
            each.map(|argument| evaluator.given(argument)).collect()
        };
        // Only the declaration in the class shows what a call may leave out.
        let declared = |id: u32| {
            let named = self.by_name.get(name.as_str())?.iter().copied();
            // Overloads with the same number of parameters can share a definition.
            named
                .filter(|&other| self.definition_of(other) == Some(id))
                .filter_map(|list| parameter_list(self.header(list), name))
                .min_by_key(|(_, required, _)| *required)
        };
        let mut fitting: Vec<(u32, Vec<u8>)> = Vec::new();
        for &id in &candidates {
            let (types, mut required, mut open) = parameter_list(self.header(id), name)?;
            if given.len() < required
                && let Some((_, least, more)) = declared(id)
            {
                required = least;
                open |= more;
            }
            if given.len() < required || given.len() > types.len() && !open {
                continue;
            }
            let fits: Option<Vec<u8>> = given
                .iter()
                .enumerate()
                .map(|(at, given)| match types.get(at) {
                    Some(wanted) => self.cpp_fits(given, wanted, id, file),
                    None => Some(0),
                })
                .collect();
            if let Some(fits) = fits {
                fitting.push((id, fits));
            }
        }
        // Declarations stand beside their definitions, and a receiver chooses by `const`.
        if fitting.len() > 1 {
            let constant = match reference.qualifier.as_deref() {
                None | Some("this") => reference.scope.map(|scope| {
                    let around = &self.symbols[(scope + self.base[file as usize]) as usize];
                    is_constant(&around.signature, &around.name)
                }),
                Some(qualifier) => {
                    let constant = |held: Written| {
                        let text = self.cpp_alias(held).text;
                        text.contains("const ") || text.contains(" const")
                    };
                    // A header states it, another variable is not always kept with its `const`.
                    let stated = evaluator.parameter(qualifier);
                    let stated = stated.filter(|held| self.cpp_objects(held).is_some());
                    stated.map(constant).or_else(|| {
                        let held = evaluator.expression(qualifier).map(constant);
                        held.filter(|&constant| constant)
                    })
                }
            };
            if let Some(constant) = constant {
                let own = |id: u32| {
                    let symbol = &self.symbols[id as usize];
                    is_constant(&symbol.signature, &symbol.name)
                };
                let twins: Vec<bool> = fitting
                    .iter()
                    .map(|(id, fits)| {
                        fitting.iter().any(|(other, others)| {
                            other != id && fits == others && own(*other) != own(*id)
                        })
                    })
                    .collect();
                let mut twin = twins.into_iter();
                fitting.retain(|(id, ..)| !twin.next().unwrap_or(false) || own(*id) == constant);
            }
        }
        let beats = |one: &(u32, Vec<u8>), other: &(u32, Vec<u8>)| {
            let pairs = || one.1.iter().zip(&other.1);
            let better = pairs().any(|(one, other)| one > other);
            pairs().all(|(one, other)| one >= other) && better
        };
        let best = fitting.iter().find(|one| {
            fitting
                .iter()
                .all(|other| one.0 == other.0 || beats(one, other))
        });
        let found: Ids = match best {
            Some(best) => smallvec::smallvec![best.0],
            None => fitting.iter().map(|one| one.0).collect(),
        };
        let fewer = found.len() < group.len() || found.iter().any(|id| !group.contains(id));
        (!found.is_empty() && fewer).then_some(found)
    }

    /// How well an argument fits a parameter: 3 for the very type, 2 for one that leads there by
    /// itself, 1 where the text says too little or a number converts, 0 where only a conversion of
    /// a class could; `None` where it cannot be passed.
    fn cpp_fits(&self, given: &Given, wanted: &str, id: u32, home: u32) -> Option<u8> {
        let symbol = &self.symbols[id as usize];
        let fields = &self.cpp_file(symbol.file).fields;
        let plain = plain_type(wanted);
        let base = plain.trim_end_matches('*');
        let variable = base.len() < 3 && base.starts_with(char::is_uppercase)
            || fields
                .get(&(symbol.name.as_str(), "<()"))
                .is_some_and(|names| names.split(',').any(|name| name == base));
        let pointer = plain.ends_with('*');
        let function =
            plain.contains("(*") || plain.contains("(&") || plain.starts_with("std::function");
        if matches!(given, Given::Unknown) || plain.is_empty() {
            return Some(1);
        }
        if variable {
            let passes =
                !pointer || matches!(given, Given::Text | Given::Null | Given::Pointer(..));
            return passes.then_some(1);
        }
        if function {
            return match given {
                Given::Function | Given::Null => Some(2),
                Given::Text | Given::Number(..) => None,
                _ => Some(0),
            };
        }
        let scope = Some(id - self.base[symbol.file as usize]);
        let meant = self.cpp_alias(Written {
            text: wanted.to_owned(),
            file: symbol.file,
            scope,
            home,
        });
        let plain = plain_type(&meant.text);
        let pointer = pointer || plain.ends_with('*');
        let number = is_number(&plain);
        let text = plain.starts_with("std::string") || plain.starts_with("std::basic_string");
        let class = if number || pointer || plain.starts_with("std::") {
            None
        } else {
            self.cpp_objects(&meant)
        };
        let enumerated = class.as_ref().is_some_and(|types| {
            types
                .iter()
                .all(|&id| self.symbols[id as usize].kind == SymKind::Enum)
        });
        match given {
            Given::Unknown => Some(1),
            // `const char_t *`, `const XML_Char *`
            Given::Text if pointer => {
                if plain.to_ascii_lowercase().contains("char") {
                    return Some(3);
                }
                let inner = Written {
                    text: plain.trim_end_matches('*').to_owned(),
                    ..meant
                };
                self.cpp_objects(&inner).is_none().then_some(1)
            }
            Given::Text if text => Some(2),
            Given::Text => {
                (!number || plain == "bool").then_some(u8::from(!number && class.is_none()))
            }
            Given::Null => {
                let held = plain.contains("_ptr<");
                (pointer || held || number || class.is_some()).then_some(if pointer {
                    2
                } else {
                    0
                })
            }
            Given::Number(kind) if number => Some(if *kind == plain { 3 } else { 1 }),
            Given::Number(kind) => {
                let zero = kind == "0" && pointer;
                (zero || class.is_some() && !enumerated).then_some(0)
            }
            Given::Pointer(kind, types) if pointer => {
                if *kind == plain {
                    return Some(3);
                }
                if plain == "void*" {
                    return Some(1);
                }
                let inner = Written {
                    text: plain.trim_end_matches('*').to_owned(),
                    ..meant
                };
                let (Some(types), Some(wanted)) = (types, self.cpp_objects(&inner)) else {
                    return Some(1);
                };
                self.cpp_below(types, &wanted)
            }
            Given::Pointer(kind, _) if text => (kind == "char*").then_some(2),
            Given::Pointer(..) => (!number || plain == "bool").then_some(0),
            Given::Function => class.is_some().then_some(0),
            Given::Class(types) => match class {
                Some(wanted) if enumerated => self.cpp_below(types, &wanted),
                Some(wanted) => self.cpp_below(types, &wanted).or(Some(0)),
                None => Some(0),
            },
            // `std::stringstream` is an `std::istream` and no text.
            Given::Other(kind) if base_name(kind).contains("stream") => {
                let name = |text| standard(text).unwrap_or(base_name(text)).to_owned();
                let (of_wide, for_wide) = (kind.contains("<wchar_t"), plain.contains("<wchar_t"));
                let (kind, base) = (name(kind), name(&plain));
                if (of_wide || kind.starts_with('w')) != (for_wide || base.starts_with('w')) {
                    return class.is_some().then_some(0);
                }
                let meant = |way: &str| {
                    let both = !kind.starts_with(['i', 'o']) && !kind.starts_with("basic_");
                    base == format!("{way}stream")
                        || base == format!("basic_{way}stream") && {
                            both || kind.trim_start_matches("basic_").starts_with(way)
                        }
                };
                if base == kind {
                    Some(3)
                } else if meant("i") && !kind.starts_with('o')
                    || meant("o") && !kind.starts_with("is") && !kind.starts_with("if")
                {
                    Some(2)
                } else {
                    (class.is_some() || !(number || pointer || plain.starts_with("std::")))
                        .then_some(0)
                }
            }
            Given::Other(kind) => {
                let same = base_name(kind) == base_name(&plain);
                Some(if same { 3 } else { u8::from(text) })
            }
        }
    }

    /// 3 for the very class, 2 for a class above it.
    fn cpp_below(&self, given: &Ids, wanted: &Ids) -> Option<u8> {
        if given.iter().any(|class| wanted.contains(class)) {
            return Some(3);
        }
        let above = given.iter().any(|&class| {
            let above = self.declaring_types(class);
            above.iter().any(|class| wanted.contains(class))
        });
        above.then_some(2)
    }

    /// The methods of the class of `target`, named `owner`, with the same name. Another class of
    /// that name, in a function or a namespace of its own, has none of them.
    fn cpp_methods(&self, target: u32, owner: &str) -> Ids {
        let name = self.symbols[target as usize].name.as_str();
        let named = self.by_name.get(name).into_iter().flatten().copied();
        let mut found: Ids = named
            .filter(|&id| {
                let symbol = &self.symbols[id as usize];
                symbol.kind.is_callable()
                    && self.file_type(symbol.file) == Some(FileType::Cpp)
                    && Self::normalized_owner(&self.owner_name(id)) == owner
            })
            .collect();
        let inside = |id: u32| {
            let parent = self.symbols[id as usize].parent;
            let class = self.symbols.get(parent as usize)?.kind.is_type();
            class.then_some(parent)
        };
        // The class around each method, for one outside of it around its declaration.
        let mut classes: Vec<(u32, u32)> = Vec::new();
        for &id in &found {
            if let Some(class) = inside(id) {
                classes.push((id, class));
                let defined = self.definitions_of(id);
                classes.extend(defined.into_iter().map(|defined| (defined, class)));
            }
        }
        let own: Ids = classes
            .iter()
            .filter(|(id, _)| *id == target)
            .map(|(_, class)| *class)
            .collect();
        if !own.is_empty() {
            found.retain(|id| {
                let mut known = classes.iter().filter(|(other, _)| other == id).peekable();
                known.peek().is_none() || known.any(|(_, class)| own.contains(class))
            });
        }
        found
    }

    /// The methods of the class `owner` with the name of `target` that take the very classes.
    fn cpp_chosen(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        written: &str,
        target: u32,
        owner: &str,
    ) -> Option<Ids> {
        let name = &self.symbols[target as usize].name;
        let candidates = self.cpp_methods(target, owner);
        if candidates.len() < 2 {
            return None;
        }
        let evaluator = Evaluator {
            index: self,
            file,
            imports,
            reference,
        };
        let arguments: Vec<Option<Ids>> = written
            .split('\t')
            .map(|argument| {
                let value = self.cpp_alias(evaluator.expression(argument)?);
                self.cpp_objects(&value)
            })
            .collect();
        // Whether a candidate takes the very classes, and none where it says too little.
        let takes = |id: u32| -> Option<Option<bool>> {
            let symbol = &self.symbols[id as usize];
            let parameters = parameters(self.header(id), name)?;
            if parameters.len() != arguments.len() {
                return Some(None);
            }
            let scope = Some(id - self.base[symbol.file as usize]);
            let mut same = false;
            for (parameter, argument) in parameters.into_iter().zip(&arguments) {
                let Some(argument) = argument else { continue };
                let wanted = self.cpp_objects(&self.cpp_alias(Written {
                    text: parameter,
                    file: symbol.file,
                    scope,
                    home: file,
                }))?;
                if !wanted.iter().any(|class| argument.contains(class)) {
                    return Some(Some(false));
                }
                same = true;
            }
            same.then_some(Some(true))
        };
        let mut found = Ids::new();
        let mut others = false;
        for id in candidates {
            match takes(id)? {
                Some(true) => found.push(id),
                Some(false) => others = true,
                None => {}
            }
        }
        (others && !found.is_empty()).then_some(found)
    }

    /// The constructor that `cv(mu)` or `Base(1)` in the initializer list of a constructor runs.
    fn cpp_initialized(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let owner = *self.owner_type(file, reference.scope)?.first()?;
        let symbol = &self.symbols[owner as usize];
        let name = reference.name.as_str();
        let fields = &self.cpp_file(symbol.file).fields;
        let written = fields.get(&(symbol.name.as_str(), name)).copied();
        let written = written.or_else(|| self.field_types.get(&(owner, name)).copied());
        let types = match written {
            Some(written) if written.ends_with(['*', '&']) => return None,
            Some(written) => self.cpp_objects(&Written {
                text: written.to_owned(),
                file: symbol.file,
                scope: Some(owner - self.base[symbol.file as usize]),
                home: file,
            })?,
            None => {
                let mut bases = self.supertypes.get(&owner).into_iter().flatten();
                let base = bases.find(|&&base| *self.symbols[base as usize].name == *name)?;
                smallvec::smallvec![*base]
            }
        };
        let classes: Ids = types
            .into_iter()
            .filter(|&id| {
                matches!(
                    self.symbols[id as usize].kind,
                    SymKind::Class | SymKind::Struct
                )
            })
            .collect();
        (!classes.is_empty()).then(|| pick_members(self, classes, Confidence::Exact, NO_ARITY))
    }

    fn cpp_members(&self, types: &Ids, name: &str, arity: u8) -> Option<Outcome> {
        let found: Ids = types
            .iter()
            .flat_map(|&owner| self.members(owner, name))
            .filter(|&member| self.symbols[member as usize].kind.is_callable())
            .collect();
        (!found.is_empty()).then(|| pick_members(self, found, Confidence::Exact, arity))
    }

    /// The classes of the project that a type names.
    fn cpp_objects(&self, written: &Written) -> Option<Ids> {
        let name = base_name(&written.text);
        if name.is_empty() || name.starts_with("std::") {
            return None;
        }
        let is_type = |&id: &u32| self.symbols[id as usize].kind.is_type();
        let resolved = self.resolve_type(written.file, None, written.scope, name);
        let mut named: Ids = resolved.map_or_else(Ids::new, |(types, _)| types);
        named.retain(|id| is_type(id));
        if named.is_empty() {
            // `struct Rep;` in the class of a header, defined where it is used, and
            // `port::CondVar` of a namespace around both.
            let (owner, last) = name.rsplit_once("::").unwrap_or(("", name));
            let suffix = format!("{owner}::{last}");
            let mut candidates: Ids = self
                .types_by_name
                .get(last)
                .into_iter()
                .flatten()
                .copied()
                .filter(is_type)
                .filter(|&id| {
                    let symbol = &self.symbols[id as usize];
                    self.file_type(symbol.file) == Some(FileType::Cpp)
                        && !self.is_local_class(id)
                        && (owner.is_empty() || symbol.qualified.ends_with(&suffix))
                })
                .collect();
            if candidates.len() > 1 {
                candidates.retain(|id| self.symbols[*id as usize].file == written.home);
            }
            named = candidates;
        }
        (!named.is_empty()).then_some(named)
    }

    /// `std::unique_ptr<Store>` for `StorePtr`.
    fn cpp_alias(&self, written: Written) -> Written {
        let mut written = written;
        for _ in 0..4 {
            let base = base_name(&written.text).to_owned();
            if base.starts_with("std::") || written.text.contains('<') {
                break;
            }
            let alias = self
                .resolve_type(written.file, None, written.scope, &base)
                .and_then(|(types, _)| {
                    let alias = |id: &u32| self.symbols[*id as usize].kind == SymKind::Alias;
                    // `#if .. using text = std::string; #else using text = Buffer; #endif`: only
                    // the class of the project has members here.
                    let outside = |id: &u32| {
                        let signature = self.symbols[*id as usize].signature.as_str();
                        let meant = signature.split_once('=').map_or(signature, |(_, it)| it);
                        meant.contains("std::")
                    };
                    let mut named = types.iter().copied().filter(alias);
                    let first = named.next()?;
                    let mut all = std::iter::once(first).chain(named);
                    all.find(|id| !outside(id)).or(Some(first))
                });
            let Some(alias) = alias else { break };
            let symbol = &self.symbols[alias as usize];
            let signature = symbol.signature.as_str();
            let target = if let Some((_, target)) = signature.split_once('=') {
                target.trim()
            } else if let Some(target) = signature.strip_prefix("typedef ") {
                target.trim_end_matches(symbol.name.as_str()).trim()
            } else {
                break;
            };
            let pointer = if written.text.ends_with('*') { "*" } else { "" };
            written = Written {
                text: format!("{}{pointer}", target.trim_end_matches(';')),
                file: symbol.file,
                scope: Some(alias - self.base[symbol.file as usize]),
                home: written.home,
            };
        }
        written
    }

    /// The type of the member `name` of an object, or of the result of calling it.
    fn cpp_member(&self, object: &Written, name: &str, call: bool) -> Option<Written> {
        let _guard = DepthGuard::enter()?;
        let object = self.cpp_alias(object.clone());
        let with = |text: String| Written {
            text,
            ..object.clone()
        };
        if let Some(text) = standard_member(&object.text, name, call) {
            return Some(with(text));
        }
        if let Some(inner) = pointed(&object.text) {
            return self.cpp_member(&with(inner), name, call);
        }
        let types = self.cpp_objects(&object)?;
        types.iter().find_map(|&owner| {
            let owners = self.declaring_types(owner);
            owners.into_iter().find_map(|owner| {
                let symbol = &self.symbols[owner as usize];
                let place = |text: &str| Written {
                    text: substituted(&self.cpp_class_head(owner), &object.text, text),
                    file: symbol.file,
                    scope: Some(owner - self.base[symbol.file as usize]),
                    home: object.home,
                };
                if !call {
                    let fields = &self.cpp_file(symbol.file).fields;
                    let written = fields.get(&(symbol.name.as_str(), name)).copied();
                    let written =
                        written.or_else(|| self.field_types.get(&(owner, name)).copied())?;
                    return Some(place(written));
                }
                let members = self.members_direct(owner, name);
                let Some(&member) = members.first() else {
                    // `store.make(1)` of a field that holds a function
                    let fields = &self.cpp_file(symbol.file).fields;
                    let written = fields.get(&(symbol.name.as_str(), name)).copied();
                    let written =
                        written.or_else(|| self.field_types.get(&(owner, name)).copied())?;
                    return self.cpp_result(&place(written));
                };
                result_type(&self.symbols[member as usize].signature, name).map(|it| place(&it))
            })
        })
    }

    /// What a call of a value gives: `std::function<Row(int)>`, `Row (*)(int)` or a class with the
    /// call operator.
    fn cpp_result(&self, value: &Written) -> Option<Written> {
        let value = self.cpp_alias(value.clone());
        let with = |text: &str| Written {
            text: text.trim().to_owned(),
            ..value.clone()
        };
        if standard(&value.text) == Some("function") {
            let held = arguments(&value.text).into_iter().next()?;
            let text = held.split_once('(')?.0;
            return (text.trim() != "void").then(|| with(text));
        }
        self.cpp_member(&value, "operator()", true)
    }

    /// What a loop over a value gives: the items of a list, what `begin()` of a class points to.
    fn cpp_element(&self, value: &Written) -> Option<Written> {
        if let Some(text) = element(&value.text) {
            return Some(Written {
                text,
                ..value.clone()
            });
        }
        let first = self.cpp_alias(self.cpp_member(value, "begin", true)?);
        match pointed(&first.text) {
            Some(text) => Some(Written { text, ..first }),
            // An iterator of the project has `Row &operator*()`.
            None => self.cpp_member(&first, "operator*", true),
        }
    }

    /// The field at a place of a class, which `auto [row, page] = pair` takes.
    fn cpp_field_at(&self, value: &Written, place: usize) -> Option<Written> {
        let owner = *self.cpp_objects(value)?.first()?;
        let file = self.symbols[owner as usize].file;
        let local = owner - self.base[file as usize];
        let fields = self
            .surface(file)?
            .fields
            .iter()
            .find(|it| it.owner == local)?;
        let name = fields.names.get(place)?.text()?;
        self.cpp_member(value, name, false)
    }

    /// `T`, `U` of `template <class T, class U> class Box`.
    fn cpp_class_head(&self, owner: u32) -> Vec<String> {
        let symbol = &self.symbols[owner as usize];
        let fields = &self.cpp_file(symbol.file).fields;
        let names = fields.get(&(symbol.name.as_str(), "<")).copied();
        names.map_or_else(Vec::new, |names| {
            names.split(',').map(str::to_owned).collect()
        })
    }
}

struct Evaluator<'i, 'a> {
    index: &'i Index<'a>,
    file: u32,
    imports: &'i Imports,
    reference: &'i Ref,
}

impl Evaluator<'_, '_> {
    fn here(&self, text: impl Into<String>) -> Written {
        Written {
            text: text.into(),
            file: self.file,
            scope: self.reference.scope,
            home: self.file,
        }
    }

    fn is_macro(&self, name: &str) -> bool {
        let named = self.index.by_name.get(name).into_iter().flatten();
        named
            .into_iter()
            .any(|&id| self.index.symbols[id as usize].kind == SymKind::Macro)
    }

    /// What the text of an argument tells of it.
    fn given(&self, argument: &str) -> Given {
        let argument = argument.trim();
        match argument {
            "" => return Given::Unknown,
            "\"" => return Given::Text,
            "[" => return Given::Function,
            "'" => return Given::Number("char".to_owned()),
            "true" | "false" => return Given::Number("bool".to_owned()),
            "nullptr" | "NULL" => return Given::Null,
            "0" => return Given::Number("0".to_owned()),
            _ => {}
        }
        let digits = argument.strip_prefix('-').unwrap_or(argument);
        if digits.starts_with(|ch: char| ch.is_ascii_digit()) {
            let digits = digits.to_ascii_lowercase();
            let hex = digits.starts_with("0x");
            let real = !hex && digits.contains(['.', 'e']);
            let kind = match (real, digits.ends_with('f') && !hex, digits.contains('u')) {
                (true, true, _) => "float",
                (true, false, _) => "double",
                (false, _, true) if digits.contains("ll") => "unsigned long long",
                (false, _, true) if digits.contains('l') => "unsigned long",
                (false, _, true) => "unsigned",
                _ if digits.contains("ll") => "long long",
                _ if digits.ends_with('l') => "long",
                _ => "int",
            };
            return Given::Number(kind.to_owned());
        }
        // `int64_t(3)`, `double(row)`
        if let Some((kind, _)) = argument.split_once('(')
            && is_number(&plain_type(kind))
        {
            return Given::Number(plain_type(kind));
        }
        // `TEXT("a")` of a macro that writes the text
        if let Some((name, rest)) = argument.split_once('(')
            && rest.starts_with('"')
            && rest.trim_end().ends_with("\")")
            && !rest.contains("\",")
            && self.is_macro(name)
        {
            return Given::Text;
        }
        let Some(held) = self.expression(argument) else {
            return Given::Unknown;
        };
        let held = self.index.cpp_alias(held);
        let plain = plain_type(&held.text);
        if plain.is_empty() || matches!(plain.as_str(), "auto" | "void") {
            return Given::Unknown;
        }
        if is_number(&plain) {
            return Given::Number(plain);
        }
        if plain.starts_with("std::") {
            return Given::Other(plain);
        }
        let types = self.index.cpp_objects(&Written {
            text: plain.trim_end_matches('*').to_owned(),
            ..held
        });
        match types {
            types if plain.ends_with('*') => Given::Pointer(plain, types),
            Some(types) => Given::Class(types),
            None => Given::Unknown,
        }
    }

    /// The type of a variable, a member of the class around the call or a global.
    fn variable(&self, name: &str) -> Option<Written> {
        let _guard = DepthGuard::enter()?;
        let byte = self.reference.byte;
        let local = self.index.cpp_file(self.file).local(name, byte);
        if let Some(local) = local {
            let before = Ref {
                byte: local.start.saturating_sub(1),
                ..self.reference.clone()
            };
            let before = Evaluator {
                reference: &before,
                ..*self
            };
            let (range, value) = match local.written.as_bytes().first() {
                Some(b'=') => (false, &local.written[1..]),
                Some(b'*') => (true, &local.written[1..]),
                _ => return Some(self.here(local.written.trim_start_matches(CPP_PLAIN))),
            };
            let (part, value) = match value.strip_prefix('[').and_then(|it| it.split_once(']')) {
                Some((part, value)) if part.bytes().all(|byte| byte.is_ascii_digit()) => {
                    (part.parse::<usize>().ok(), value)
                }
                _ => (None, value),
            };
            let mut held = self.index.cpp_alias(before.expression(value)?);
            if range {
                held = self.index.cpp_alias(self.index.cpp_element(&held)?);
            }
            if let Some(part) = part {
                let standard = base_name(&held.text).starts_with("std::");
                held = if standard {
                    Written {
                        text: arguments(&held.text).into_iter().nth(part)?,
                        ..held
                    }
                } else {
                    self.index.cpp_field_at(&held, part)?
                };
            }
            return Some(held);
        }
        let known: Option<&Binding> = self.index.binding(
            self.file,
            self.reference.scope,
            name,
            self.reference.line,
            byte,
        );
        if let Some(binding) = known {
            let text = binding.type_name.as_str();
            // A constructed value is written as `Store()`.
            return (!text.is_empty()).then(|| self.here(text.trim_end_matches("()")));
        }
        self.parameter(name).or_else(|| {
            let this = self.this()?;
            self.index.cpp_member(&this, name, false)
        })
    }

    /// The type of a parameter of the function around the call, as its header writes it.
    fn parameter(&self, name: &str) -> Option<Written> {
        let around = self.reference.scope? + self.index.base[self.file as usize];
        let symbol = &self.index.symbols[around as usize];
        if !symbol.kind.is_callable() {
            return None;
        }
        let signature = self.index.header(around);
        let open = signature.find(&format!("{}(", symbol.name))? + symbol.name.len();
        let close = open + closing(&signature[open..], '(', ')')?;
        let list = format!("<{}>", &signature[open + 1..close]);
        arguments(&list).into_iter().find_map(|part| {
            let written = part.split('=').next()?.trim_end();
            let (written, array) = match written.strip_suffix("[]") {
                Some(written) => (written, "*"),
                None => (written, ""),
            };
            let written = written.strip_suffix(name)?;
            let ends = written.ends_with([' ', '*', '&']) && !written.trim().is_empty();
            ends.then(|| self.here(format!("{}{array}", written.trim())))
        })
    }

    /// The class around the call.
    fn this(&self) -> Option<Written> {
        let index = self.index;
        let owner = *index.owner_type(self.file, self.reference.scope)?.first()?;
        let symbol = &index.symbols[owner as usize];
        let parent =
            (symbol.parent != NONE).then(|| symbol.parent - index.base[symbol.file as usize]);
        Some(Written {
            text: symbol.name.to_string(),
            file: symbol.file,
            scope: parent.or(Some(owner - index.base[symbol.file as usize])),
            home: self.file,
        })
    }

    /// The type of an expression as written.
    fn expression(&self, text: &str) -> Option<Written> {
        let _guard = DepthGuard::enter()?;
        let text = text.trim();
        if let Some((sign, at)) = operator(text) {
            if sign == "?" {
                // `wide ? row : other`
                let behind = &text[at + 1..];
                let other = split_at(behind, ':')?;
                return self
                    .expression(&behind[..other])
                    .or_else(|| self.expression(&behind[other + 1..]));
            }
            let left = self.expression(&text[..at]);
            return self.computed(left, sign, &text[at + sign.len()..]);
        }
        for sign in ["-", "!", "~", "++", "--"] {
            if let Some(rest) = text.strip_prefix(sign)
                && !(sign == "-" && rest.starts_with('-'))
            {
                let held = self.expression(rest)?;
                let method = format!("operator{sign}");
                return self.index.cpp_member(&held, &method, true);
            }
        }
        if let Some(rest) = text.strip_prefix('*') {
            let held = self.index.cpp_alias(self.expression(rest)?);
            return match pointed(&held.text) {
                Some(text) => Some(Written { text, ..held }),
                None => self.index.cpp_member(&held, "operator*", true),
            };
        }
        if let Some(rest) = text.strip_prefix('&') {
            let held = self.expression(rest)?;
            let text = format!("{}*", held.text);
            return Some(Written { text, ..held });
        }
        if let Some(rest) = text.strip_prefix("new ") {
            let end = rest.find(['(', '{', '[']).unwrap_or(rest.len());
            return Some(self.here(format!("{}*", rest[..end].trim())));
        }
        let (mut held, mut rest) = self.primary(text)?;
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                return Some(held);
            }
            if rest.starts_with('[') {
                let close = closing(rest, '[', ']')?;
                held = self.index.cpp_alias(held);
                held = match subscript(&held.text).filter(|_| !rest[1..close].trim().is_empty()) {
                    Some(text) => Written { text, ..held },
                    None => self.index.cpp_member(&held, "operator[]", true)?,
                };
                rest = &rest[close + 1..];
                continue;
            }
            rest = rest
                .strip_prefix("->")
                .or_else(|| rest.strip_prefix('.'))?
                .trim_start();
            let end = rest
                .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                .unwrap_or(rest.len());
            let name = &rest[..end];
            rest = rest[end..].trim_start();
            if rest.starts_with('<')
                && let Some(close) = closing(rest, '<', '>')
                && rest[close + 1..].starts_with('(')
            {
                rest = &rest[close + 1..];
            }
            let call = rest.starts_with('(');
            if call {
                rest = &rest[closing(rest, '(', ')')? + 1..];
            }
            held = self.index.cpp_member(&held, name, call)?;
        }
    }

    /// The first operand of an expression and what follows it.
    fn primary<'t>(&self, text: &'t str) -> Option<(Written, &'t str)> {
        if text.starts_with('(') {
            let close = closing(text, '(', ')')?;
            let inner = text[1..close].trim();
            let rest = &text[close + 1..];
            // `((Store*)raw)->open()`
            if inner.starts_with('(')
                && let Some(end) = closing(inner, '(', ')')
                && inner[end + 1..].starts_with(|ch: char| ch.is_alphanumeric() || ch == '_')
            {
                return Some((self.here(inner[1..end].trim()), rest));
            }
            return Some((self.expression(inner)?, rest));
        }
        let end = path_end(text);
        let path = text[..end].trim();
        let mut rest = text[end..].trim_start();
        let mut template = "";
        if rest.starts_with('<')
            && let Some(close) = closing(rest, '<', '>')
        {
            template = rest[1..close].trim();
            rest = rest[close + 1..].trim_start();
        }
        if path.is_empty() {
            return None;
        }
        // `Row{}`, `std::pair{row, page}`
        let class = path
            .rsplit("::")
            .next()
            .is_some_and(|name| name.starts_with(|ch: char| ch.is_ascii_uppercase()))
            || path.starts_with("std::");
        let braced = rest.starts_with('{') && (class || !template.is_empty());
        let list = if rest.starts_with('(') || braced {
            let brackets = if rest.starts_with('(') {
                ('(', ')')
            } else {
                ('{', '}')
            };
            let close = closing(rest, brackets.0, brackets.1)?;
            let inner = &rest[1..close];
            rest = &rest[close + 1..];
            Some(inner)
        } else {
            None
        };
        let Some(list) = list else {
            return match path {
                "this" => Some((self.this()?, rest)),
                _ => Some((self.variable(path)?, rest)),
            };
        };
        let name = path.rsplit("::").next().unwrap_or(path);
        let held = match name {
            "static_cast"
            | "dynamic_cast"
            | "const_cast"
            | "reinterpret_cast"
            | "static_pointer_cast"
            | "dynamic_pointer_cast"
                if !template.is_empty() =>
            {
                if name.ends_with("pointer_cast") {
                    self.here(format!("std::shared_ptr<{template}>"))
                } else {
                    self.here(template)
                }
            }
            "make_unique" if !template.is_empty() => {
                self.here(format!("std::unique_ptr<{template}>"))
            }
            "make_shared" if !template.is_empty() => {
                self.here(format!("std::shared_ptr<{template}>"))
            }
            "move" | "forward" | "ref" | "cref" | "as_const" if path.starts_with("std::") => {
                self.expression(list)?
            }
            "decltype" => self.expression(list)?,
            _ if path.starts_with("std::") => self.library(path, name, template, list)?,
            _ => self.called(path, template, list)?,
        };
        Some((held, rest))
    }

    /// `row + other` by the operator of the class or a free one; `None` for one of the language.
    fn computed(&self, left: Option<Written>, sign: &str, right: &str) -> Option<Written> {
        let method = format!("operator{sign}");
        let left = left?;
        if let Some(found) = self.index.cpp_member(&left, &method, true) {
            return Some(found);
        }
        let types = self
            .index
            .cpp_objects(&self.index.cpp_alias(left.clone()))?;
        let _ = right;
        // `Row operator*(const Row&, int)`
        let class = types.first()?;
        let free = self.index.by_name.get(method.as_str())?;
        free.iter().take(16).find_map(|&function| {
            let symbol = &self.index.symbols[function as usize];
            let first = parameters(self.index.header(function), &symbol.name)?
                .into_iter()
                .next()?;
            let place = |text: String| Written {
                text,
                file: symbol.file,
                scope: Some(function - self.index.base[symbol.file as usize]),
                home: self.file,
            };
            let takes = self.index.cpp_objects(&place(first))?;
            (symbol.kind.is_callable() && takes.contains(class))
                .then(|| result_type(&symbol.signature, &symbol.name).map(place))?
        })
    }

    /// What a function or type of the standard library gives for its arguments.
    fn library(&self, path: &str, name: &str, template: &str, list: &str) -> Option<Written> {
        let given = split(list);
        let value = |at: usize| {
            let value = self.expression(given.get(at)?)?;
            Some(self.index.cpp_alias(value))
        };
        let plain = |text: &str| bare_reference(text).to_owned();
        let with = |held: Written, text: String| Some(Written { text, ..held });
        match name {
            "get" | "get_if" | "any_cast" | "holds_alternative" if !template.is_empty() => {
                let pointer = if name == "get_if" { "*" } else { "" };
                if let Ok(place) = template.parse::<usize>() {
                    let held = value(0)?;
                    let text = arguments(&held.text).into_iter().nth(place)?;
                    return with(held, format!("{text}{pointer}"));
                }
                return Some(self.here(format!("{template}{pointer}")));
            }
            "make_pair" | "make_tuple" | "pair" | "tuple" if template.is_empty() => {
                let values: Option<Vec<Written>> = (0..given.len().min(6)).map(value).collect();
                let values = values?;
                let texts: Vec<String> = values.iter().map(|value| plain(&value.text)).collect();
                let kind = name.trim_start_matches("make_");
                let first = values.into_iter().next()?;
                return with(first, format!("std::{kind}<{}>", texts.join(", ")));
            }
            "make_optional" | "optional" | "vector" | "deque" | "list" | "set"
                if template.is_empty() =>
            {
                let held = value(0)?;
                let text = plain(&held.text);
                let kind = name.trim_start_matches("make_");
                return with(held, format!("std::{kind}<{text}>"));
            }
            "make_optional" => return Some(self.here(format!("std::optional<{template}>"))),
            "find" | "find_if" | "find_if_not" | "max_element" | "min_element" | "lower_bound"
            | "upper_bound" | "remove" | "remove_if" | "unique" | "partition" | "next" | "prev"
            | "adjacent_find" | "search"
                if !path.starts_with("std::ranges::") =>
            {
                return value(0);
            }
            "max" | "min" if path.starts_with("std::ranges::") => {
                let held = value(0)?;
                return self.index.cpp_element(&held);
            }
            "max" | "min" | "clamp" | "exchange" => return value(0),
            "accumulate" | "reduce" => return value(2),
            "begin" | "cbegin" | "end" | "cend" => {
                let held = value(0)?;
                let item = self.index.cpp_element(&held)?;
                let text = format!("{ITERATOR}<{}>", item.text);
                return with(item, text);
            }
            _ => {}
        }
        let known = POINTERS.contains(&name)
            || LISTS.contains(&name)
            || MAPS.contains(&name)
            || matches!(
                name,
                "pair" | "tuple" | "function" | "variant" | "future" | "weak_ptr"
            );
        (known && !template.is_empty()).then(|| self.here(format!("{path}<{template}>")))
    }

    /// The result of a function template: `T` by what is written or by the arguments.
    fn templated(&self, symbol: u32, template: &str, given: &str, result: &str) -> Option<String> {
        let record = &self.index.symbols[symbol as usize];
        let signature = self.index.header(symbol);
        // The reader keeps the names of `template <class T>` apart from the signature.
        let fields = &self.index.cpp_file(record.file).fields;
        let names: Vec<String> = fields
            .get(&(record.name.as_str(), "<()"))
            .map(|names| names.split(',').map(str::to_owned).collect())
            .unwrap_or_default();
        if names.is_empty() {
            return Some(result.to_owned());
        }
        let mut values: Vec<Option<String>> = vec![None; names.len()];
        for (value, written) in values.iter_mut().zip(split(template)) {
            if !written.is_empty() {
                *value = Some(written.to_owned());
            }
        }
        let parameters = parameters(signature, &record.name).unwrap_or_default();
        for (parameter, argument) in parameters.iter().zip(split(given)) {
            let used = names.iter().position(|name| mentions(parameter, name));
            let Some(place) = used.filter(|&place| values[place].is_none()) else {
                continue;
            };
            let Some(held) = self.expression(argument) else {
                continue;
            };
            let held = self.index.cpp_alias(held);
            let wanted = bare(parameter);
            values[place] = if wanted == names[place] {
                Some(bare_reference(&held.text).to_owned())
            } else if base_name(wanted) == base_name(&held.text) {
                // `const std::vector<T>& rows`
                let at = arguments(wanted)
                    .iter()
                    .position(|part| bare(part) == names[place]);
                at.and_then(|at| arguments(&held.text).into_iter().nth(at))
            } else {
                None
            };
        }
        // An open parameter in the result says nothing.
        if names
            .iter()
            .zip(&values)
            .any(|(name, value)| value.is_none() && mentions(result, name))
        {
            return None;
        }
        let application: Vec<String> = values
            .into_iter()
            .map(|value| value.unwrap_or_else(|| "void".to_owned()))
            .collect();
        let application = format!("<{}>", application.join(", "));
        Some(substituted(&names, &application, result))
    }

    /// The result of `make(..)`, `Store::make(..)` or the object `Store(..)`.
    fn called(&self, path: &str, template: &str, given: &str) -> Option<Written> {
        let index = self.index;
        // `make(1)` of a name that holds a function or an object with the call operator
        if template.is_empty() && !path.contains("::") && self.is_variable(path) {
            return index.cpp_result(&self.variable(path)?);
        }
        if !template.is_empty() {
            let text = format!("{path}<{template}>");
            if index.cpp_objects(&self.here(text.clone())).is_some() {
                return Some(self.here(text));
            }
        }
        let call = receiver_call(
            path,
            self.reference.scope,
            self.reference.line,
            self.reference.byte,
        );
        let Outcome::Targets(targets, _) = index.resolve_ref(self.file, self.imports, &call) else {
            return None;
        };
        let &(target, _) = targets.first()?;
        let symbol = index.symbols.get(target as usize)?;
        let scope = Some(target - index.base[symbol.file as usize]);
        if symbol.kind.is_type() {
            return Some(self.here(path));
        }
        // A constructor stands for its class.
        if symbol.parent != NONE && index.symbols[symbol.parent as usize].name == symbol.name {
            return Some(self.here(path));
        }
        let text = result_type(&symbol.signature, &symbol.name)?;
        let text = self.templated(target, template, given, &text)?;
        Some(Written {
            text,
            file: symbol.file,
            scope,
            home: self.file,
        })
    }

    /// Whether a name is a variable here and no function.
    fn is_variable(&self, name: &str) -> bool {
        let reference = self.reference;
        self.index
            .cpp_file(self.file)
            .local(name, reference.byte)
            .is_some()
            || self
                .index
                .binding(
                    self.file,
                    reference.scope,
                    name,
                    reference.line,
                    reference.byte,
                )
                .is_some()
    }
}

/// The parts of a list between commas outside of brackets.
fn split(list: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = list;
    while let Some(at) = split_at(rest, ',') {
        found.push(rest[..at].trim());
        rest = &rest[at + 1..];
    }
    if !rest.trim().is_empty() {
        found.push(rest.trim());
    }
    found
}

/// The first `sign` outside of brackets and texts. `a < b, c` is told from `F<a, b>` by the `>`.
fn split_at(text: &str, sign: char) -> Option<usize> {
    let mut at = 0;
    while let Some(ch) = text[at..].chars().next() {
        let rest = &text[at..];
        if ch == sign && !(sign == ':' && (rest.starts_with("::") || text[..at].ends_with(':'))) {
            return Some(at);
        }
        let close = match ch {
            '(' => closing(rest, '(', ')'),
            '[' => closing(rest, '[', ']'),
            '{' => closing(rest, '{', '}'),
            '<' => closing(rest, '<', '>').filter(|&end| {
                !rest[..end].contains([';', '&', '|']) || rest[..end].ends_with(['&', '*'])
            }),
            '"' | '\'' => rest[1..].find(ch).map(|end| end + 1),
            _ => None,
        };
        at += close.map_or(ch.len_utf8(), |end| end + 1);
    }
    None
}

/// The operator between the operands of an expression that is read last, and its place.
fn operator(text: &str) -> Option<(&'static str, usize)> {
    if let Some(at) = split_at(text, '?') {
        return Some(("?", at));
    }
    for (sign, others) in [
        ("+=", ""),
        ("-=", ""),
        ("*=", ""),
        ("/=", ""),
        ("|", "|="),
        ("+", "+="),
        ("-", "-=>"),
        ("*", "="),
        ("/", "/="),
        ("%", "="),
    ] {
        let first = sign.chars().next()?;
        let mut from = 0;
        while let Some(found) = split_at(&text[from..], first) {
            let at = from + found;
            let behind = &text[at + 1..];
            let before = text[..at].trim_end();
            // A sign behind another one, or in front of everything, has one operand.
            let binary = before.ends_with(|ch: char| {
                ch.is_alphanumeric() || matches!(ch, '_' | ')' | ']' | '}' | '"')
            });
            let whole = if sign.len() == 2 {
                behind.starts_with('=')
            } else {
                !behind.starts_with(|ch: char| others.contains(ch))
            };
            if binary && whole && at > 0 {
                return Some((sign, at));
            }
            from = at + 1;
            if whole || behind.starts_with(first) {
                from += usize::from(behind.starts_with(first));
            }
        }
    }
    None
}

/// Whether a type is written with a name.
fn mentions(text: &str, name: &str) -> bool {
    text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .any(|word| word == name)
}

/// A type without `const` and `&`, the pointer kept.
fn bare_reference(text: &str) -> &str {
    let text = text.trim().trim_end_matches(['&', ' ']);
    let text = text.strip_suffix(" const").unwrap_or(text);
    text.strip_prefix("const ").unwrap_or(text).trim()
}

/// The types of `(const Slice& a, int n = 0)` behind the name; none for a signature that was cut.
fn parameters(signature: &str, name: &str) -> Option<Vec<String>> {
    if signature.contains('…') {
        return None;
    }
    let open = signature.find(&format!("{name}("))? + name.len();
    let close = open + closing(&signature[open..], '(', ')')?;
    let list = format!("<{}>", &signature[open + 1..close]);
    let mut found = arguments(&list);
    found.retain(|part| !part.is_empty() && part != "void");
    for part in &mut found {
        let written = part.split('=').next().unwrap_or(part).trim();
        let typed = written.trim_end_matches(|ch: char| ch.is_alphanumeric() || ch == '_');
        // `int` alone is the type itself.
        *part = if typed.trim().is_empty() || typed.ends_with("::") {
            written
        } else {
            typed.trim()
        }
        .to_owned();
    }
    Some(found)
}

/// More overloads than anybody tells apart by hand; each costs a look at every argument.
const OVERLOADS: usize = 64;

/// What is known of an argument.
enum Given {
    Unknown,
    /// A string literal.
    Text,
    Null,
    Function,
    /// A built-in number or `bool` as it is written, `0` for the literal.
    Number(String),
    /// A pointer with the classes it leads to.
    Pointer(String, Option<Ids>),
    Class(Ids),
    /// A type of the standard library.
    Other(String),
}

/// `char*` of `const char * const`, `unsigned` of `unsigned int&`.
fn plain_type(text: &str) -> String {
    let words = text
        .split(|ch: char| ch.is_whitespace() || ch == '&')
        .filter(|word| {
            !matches!(
                *word,
                "" | "const" | "volatile" | "struct" | "class" | "enum" | "typename"
            )
        });
    let joined = words.collect::<Vec<_>>().join(" ").replace(" *", "*");
    let name = joined.strip_prefix("std::").filter(|name| is_number(name));
    match name.unwrap_or(&joined) {
        "unsigned int" => "unsigned".to_owned(),
        "signed" | "signed int" | "int32_t" => "int".to_owned(),
        "uint32_t" => "unsigned".to_owned(),
        "long int" => "long".to_owned(),
        "long long int" => "long long".to_owned(),
        name => name.to_owned(),
    }
}

fn is_number(name: &str) -> bool {
    matches!(
        name,
        "bool"
            | "char"
            | "short"
            | "int"
            | "unsigned"
            | "signed"
            | "long"
            | "float"
            | "double"
            | "0"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "wchar_t"
            | "long double"
    ) || name.starts_with("unsigned ")
        || name.starts_with("signed ")
        || matches!(name, "long int" | "long long" | "long long int")
        || name
            .strip_suffix("_t")
            .map(|name| name.trim_start_matches('u'))
            .and_then(|name| name.strip_prefix("int"))
            .is_some_and(|bits| matches!(bits, "8" | "16" | "32" | "64"))
}

/// Whether a method is `const`: `int size() const`.
fn is_constant(signature: &str, name: &str) -> bool {
    let Some(open) = signature
        .find(&format!("{name}("))
        .map(|at| at + name.len())
    else {
        return false;
    };
    closing(&signature[open..], '(', ')').is_some_and(|close| {
        let behind = &signature[open + close + 1..];
        behind
            .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .take_while(|word| *word != "override")
            .any(|word| word == "const")
    })
}

/// The types behind the name, how many of them a call has to give and whether it can give more.
fn parameter_list(signature: &str, name: &str) -> Option<(Vec<String>, usize, bool)> {
    if signature.contains('…') {
        return None;
    }
    let open = signature.find(&format!("{name}("))? + name.len();
    let close = open + closing(&signature[open..], '(', ')')?;
    let list = format!("<{}>", &signature[open + 1..close]);
    let mut written = arguments(&list);
    written.retain(|part| !part.is_empty() && part != "void");
    let open_end = written.iter().any(|part| part.contains("..."));
    written.retain(|part| part != "...");
    let required = written
        .iter()
        .take_while(|part| !part.contains('=') && !part.contains("..."))
        .count();
    Some((
        parameters(signature, name)?
            .into_iter()
            .filter(|part| part != "...")
            .collect(),
        required,
        open_end,
    ))
}

/// End of `app::Store` at the start of an expression.
fn path_end(text: &str) -> usize {
    let mut at = 0;
    let bytes = text.as_bytes();
    while at < bytes.len() {
        if bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_' || bytes[at] >= 128 {
            at += 1;
        } else if text[at..].starts_with("::") {
            at += 2;
        } else {
            break;
        }
    }
    at
}

fn closing(text: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0_usize;
    let mut quote = None;
    let mut previous = ' ';
    for (at, ch) in text.char_indices() {
        if let Some(open) = quote {
            if ch == open && previous != '\\' {
                quote = None;
            }
        } else if matches!(ch, '"' | '\'') {
            quote = Some(ch);
        } else if ch == open {
            depth += 1;
        } else if ch == close && !(close == '>' && previous == '-') {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(at);
            }
        }
        previous = ch;
    }
    None
}

/// The type without `const`, references and pointers.
fn bare(text: &str) -> &str {
    let mut text = text.trim();
    loop {
        let shorter = text
            .trim_end_matches(['&', '*', ' '])
            .trim_end_matches(" const")
            .trim_start_matches("const ")
            .trim_start_matches("typename ")
            .trim_start_matches("struct ")
            .trim_start_matches("class ")
            .trim();
        if shorter == text {
            return text;
        }
        text = shorter;
    }
}

/// `app::Box` of `const app::Box<app::Store>&`.
fn base_name(text: &str) -> &str {
    let text = bare(text);
    text.split('<').next().unwrap_or(text).trim()
}

/// `unique_ptr` of `std::unique_ptr<Store>`; `None` for a type of the project.
fn standard(text: &str) -> Option<&str> {
    base_name(text).strip_prefix("std::")
}

/// The arguments between the outer angle brackets.
fn arguments(text: &str) -> Vec<String> {
    let Some(open) = text.find('<') else {
        return Vec::new();
    };
    let Some(close) = closing(&text[open..], '<', '>') else {
        return Vec::new();
    };
    let list = &text[open + 1..open + close];
    let mut found = Vec::new();
    let mut depth = 0_i32;
    let mut start = 0;
    for (at, ch) in list.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                found.push(list[start..at].trim().to_owned());
                start = at + 1;
            }
            _ => {}
        }
    }
    found.push(list[start..].trim().to_owned());
    found
}

/// What `->` and `*` lead to.
fn pointed(text: &str) -> Option<String> {
    let trimmed = text
        .trim()
        .trim_end_matches(['&', ' '])
        .trim_end_matches(" const");
    if let Some(inner) = trimmed.strip_suffix('*') {
        return Some(inner.trim().to_owned());
    }
    // `std::vector<Row>::iterator`
    if let Some((list, kind)) = trimmed.rsplit_once(">::")
        && matches!(kind, "iterator" | "const_iterator" | "reverse_iterator")
    {
        return element(&format!("{list}>"));
    }
    let name = standard(text)?;
    if POINTERS.contains(&name) || name == "iterator" {
        return arguments(text).into_iter().next();
    }
    None
}

/// What a loop over the value gives.
fn element(text: &str) -> Option<String> {
    // `Row rows[3]`
    let trimmed = text.trim().trim_end_matches(['&', ' ']);
    if let Some(inner) = trimmed.strip_suffix('*') {
        return Some(inner.trim().to_owned());
    }
    let name = standard(text)?;
    let held = arguments(text);
    if LISTS.contains(&name) {
        return held.into_iter().next();
    }
    if MAPS.contains(&name)
        && let [key, value, ..] = held.as_slice()
    {
        return Some(format!("std::pair<{key}, {value}>"));
    }
    None
}

/// What `value[i]` gives.
fn subscript(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_end_matches(['&', ' ']);
    if let Some(inner) = trimmed.strip_suffix('*') {
        return Some(inner.trim().to_owned());
    }
    let name = standard(text)?;
    let held = arguments(text);
    if MAPS.contains(&name) {
        return held.into_iter().nth(1);
    }
    let first = (LISTS.contains(&name) || name == "unique_ptr").then(|| held.into_iter().next())?;
    first.map(|it| it.strip_suffix("[]").map_or(it.clone(), str::to_owned))
}

/// Members of the standard library that hand out what the object holds.
fn standard_member(text: &str, name: &str, call: bool) -> Option<String> {
    let kind = standard(text)?;
    if text.trim().trim_end_matches(['&', ' ']).ends_with('*') {
        return None;
    }
    let held = arguments(text);
    let first = held.first().cloned();
    if !call {
        return match (kind, name) {
            ("pair", "first") => first,
            ("pair", "second") => held.into_iter().nth(1),
            _ => None,
        };
    }
    if POINTERS.contains(&kind) {
        return match name {
            "get" | "release" if kind == "reference_wrapper" => first,
            "get" | "release" => first.map(|it| format!("{it}*")),
            "value" | "value_or" | "load" => first,
            _ => None,
        };
    }
    if matches!(kind, "future" | "shared_future") && name == "get" {
        return first;
    }
    if kind == "weak_ptr" && name == "lock" {
        return first.map(|it| format!("std::shared_ptr<{it}>"));
    }
    let list = LISTS.contains(&kind);
    let map = MAPS.contains(&kind);
    match name {
        "front" | "back" | "top" if list => first,
        "at" if list || map => subscript(text),
        "data" if list => first.map(|it| format!("{it}*")),
        "emplace" | "try_emplace" | "insert_or_assign" | "insert"
            if map || matches!(kind, "set" | "unordered_set") =>
        {
            element(text).map(|it| format!("std::pair<{ITERATOR}<{it}>, bool>"))
        }
        "begin" | "end" | "cbegin" | "cend" | "rbegin" | "rend" | "find" | "lower_bound"
        | "upper_bound" | "erase" | "insert"
            if list || map =>
        {
            element(text).map(|it| format!("{ITERATOR}<{it}>"))
        }
        "emplace_back" if list => first,
        _ => None,
    }
}

/// `text` with the arguments of `application` for the parameters of its class template.
fn substituted(parameters: &[String], application: &str, text: &str) -> String {
    if parameters.is_empty() {
        return text.to_owned();
    }
    let held = arguments(application);
    let mut done = String::new();
    let mut word = String::new();
    for ch in text.chars().chain(std::iter::once('\0')) {
        if ch.is_alphanumeric() || ch == '_' {
            word.push(ch);
            continue;
        }
        let argument = parameters
            .iter()
            .position(|parameter| *parameter == word)
            .and_then(|position| held.get(position));
        done.push_str(argument.unwrap_or(&word));
        word.clear();
        if ch != '\0' {
            done.push(ch);
        }
    }
    done
}

/// `Store*` of `static Store* make(int id)` and of `auto make() -> Store*`.
fn result_type(signature: &str, name: &str) -> Option<String> {
    let mut signature = signature.trim();
    if let Some(rest) = signature.strip_prefix("template") {
        let rest = rest.trim_start();
        signature = rest[closing(rest, '<', '>')? + 1..].trim_start();
    }
    let mut at = 0;
    let end = loop {
        let found = at + signature[at..].find(name)?;
        let behind = signature[found + name.len()..].trim_start();
        let depth = signature[..found].matches('<').count()
            - signature[..found]
                .matches('>')
                .count()
                .min(signature[..found].matches('<').count());
        let starts = !signature[..found].ends_with(|ch: char| ch.is_alphanumeric() || ch == '_');
        if starts && depth == 0 && behind.starts_with('(') {
            break found;
        }
        at = found + name.len();
    };
    let list = signature[end + name.len()..].trim_start();
    let behind = &list[closing(list, '(', ')')? + 1..];
    let mut declared = signature[..end].trim();
    // `Store* Factory::make()`
    while let Some(owner) = declared.strip_suffix("::") {
        let cut = owner
            .rfind(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == ':'))
            .map_or(0, |at| at + 1);
        declared = owner[..cut].trim();
    }
    if declared.ends_with("auto") {
        declared = behind.split_once("->")?.1.split(" override").next()?.trim();
    }
    let mut words = declared;
    while let Some(rest) = [
        "static ",
        "virtual ",
        "inline ",
        "constexpr ",
        "explicit ",
        "friend ",
        "extern ",
    ]
    .iter()
    .find_map(|word| words.strip_prefix(word))
    {
        words = rest.trim_start();
    }
    (!words.is_empty() && words != "void").then(|| words.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_are_split_at_the_sign_that_is_read_last() {
        for (text, expected) in [
            ("a + b * c", Some(("+", 2))),
            ("a * b", Some(("*", 2))),
            ("-a", None),
            ("*a", None),
            ("a->b(c - 1)", None),
            ("a ? b : c", Some(("?", 2))),
            ("F<a, b>(c)", None),
            ("a += 1", Some(("+=", 2))),
            ("a == b", None),
            ("f(a) - 1", Some(("-", 5))),
        ] {
            assert_eq!(operator(text), expected, "{text}");
        }
        assert_eq!(
            split("a, F<b, c>(d, e), g[1]"),
            ["a", "F<b, c>(d, e)", "g[1]"]
        );
        assert_eq!(split_at("a::b : c", ':'), Some(5));
    }

    #[test]
    fn types_give_what_they_hold() {
        for (text, expected) in [
            ("std::vector<Row>::iterator", Some("Row")),
            ("Row*", Some("Row")),
            ("std::unique_ptr<Row>", Some("Row")),
            ("Row", None),
        ] {
            assert_eq!(pointed(text).as_deref(), expected, "{text}");
        }
        assert_eq!(element("Row*").as_deref(), Some("Row"));
        assert_eq!(subscript("std::unique_ptr<Row[]>").as_deref(), Some("Row"));
        assert_eq!(
            standard_member("std::map<int, Row>", "emplace", true).as_deref(),
            Some("std::pair<std::iterator<std::pair<int, Row>>, bool>")
        );
        assert_eq!(bare_reference("const Row*&"), "Row*");
    }

    #[test]
    fn cut_expressions_end() {
        let text = "a ? b<c, d>(e)[f - \"g\"] + *h->i : -j{k, l} *= std::get<1>(m)";
        for end in 0..text.len() {
            for part in [&text[..end], &text[end..]] {
                let _ = (operator(part), split(part), pointed(part), element(part));
            }
        }
    }
}
