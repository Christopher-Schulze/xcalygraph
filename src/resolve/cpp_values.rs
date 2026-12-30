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
    CPP_INITIALIZER, CPP_NAMED, CPP_PLAIN, CPP_USED_NAME, CPP_USED_SPACE, NO_ARITY,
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
        self.file_type(file) == Some(FileType::Cpp)
            && !reference.name.starts_with("operator")
            && self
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
        self.cpp_members(&types, name, reference.arity).or_else(|| {
            // `held->open()` of a class with `operator->`, which has no `open` itself.
            let inner = self.cpp_member(&object, "operator->", true)?;
            let inner = self.cpp_alias(Written {
                text: inner.text.trim_end_matches('*').trim_end().to_owned(),
                ..inner
            });
            self.cpp_members(&self.cpp_objects(&inner)?, name, reference.arity)
        })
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
        let Outcome::Targets(targets, confidence) = outcome else {
            return None;
        };
        let written = *self.cpp_file(file).calls.get(&reference.byte)?;
        // A virtual call reaches a method of each class below.
        let mut owners: Vec<String> = Vec::new();
        for &(target, _) in targets {
            let owner = Self::normalized_owner(&self.owner_name(target));
            if owner.is_empty() {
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
        let candidates: Ids = self
            .by_name
            .get(name.as_str())?
            .iter()
            .copied()
            .filter(|&id| {
                let symbol = &self.symbols[id as usize];
                symbol.kind.is_callable()
                    && self.file_type(symbol.file) == Some(FileType::Cpp)
                    && Self::normalized_owner(&self.owner_name(id)) == owner
            })
            .collect();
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
            let parameters = parameters(&symbol.signature, name)?;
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
                    types
                        .into_iter()
                        .find(|&id| self.symbols[id as usize].kind == SymKind::Alias)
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
                let &member = members.first()?;
                result_type(&self.symbols[member as usize].signature, name).map(|it| place(&it))
            })
        })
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
                held.text = element(&held.text)?;
            }
            if let Some(part) = part {
                held.text = arguments(&held.text).into_iter().nth(part)?;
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
        self.this()
            .and_then(|this| self.index.cpp_member(&this, name, false))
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
        if let Some(rest) = text.strip_prefix('*') {
            let held = self.index.cpp_alias(self.expression(rest)?);
            let text = pointed(&held.text)?;
            return Some(Written { text, ..held });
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
                held = match subscript(&held.text) {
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
        let list = if rest.starts_with('(') || rest.starts_with('{') && !template.is_empty() {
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
            _ => self.called(path, template)?,
        };
        Some((held, rest))
    }

    /// The result of `make(..)`, `Store::make(..)` or the object `Store(..)`.
    fn called(&self, path: &str, template: &str) -> Option<Written> {
        let index = self.index;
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
        Some(Written {
            text,
            file: symbol.file,
            scope,
            home: self.file,
        })
    }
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
    let name = standard(text)?;
    if POINTERS.contains(&name) || name == "iterator" {
        return arguments(text).into_iter().next();
    }
    None
}

/// What a loop over the value gives.
fn element(text: &str) -> Option<String> {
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
    (LISTS.contains(&name) || name == "unique_ptr").then(|| held.into_iter().next())?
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
    if kind == "weak_ptr" && name == "lock" {
        return first.map(|it| format!("std::shared_ptr<{it}>"));
    }
    let list = LISTS.contains(&kind);
    let map = MAPS.contains(&kind);
    match name {
        "front" | "back" | "top" if list => first,
        "at" if list || map => subscript(text),
        "data" if list => first.map(|it| format!("{it}*")),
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
