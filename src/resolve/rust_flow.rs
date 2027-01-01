//! Values of Rust with the arguments of their types, for the receivers that `rust_values` leaves
//! open: `stack.pop()` of a `Stack<Row>`, what a closure gives, `Rc::new(Row::default())`, the
//! names of `Event::Row { row }`.
//!
//! A value is written as a type that means the same in every file: `#7<#9>` for types of the
//! project, `Option<#9>`, `[#9]` for every list, `(#7,#9)`, `Fn(#7)->#9`. `_` stands for a type
//! that nobody states. References and owning pointers are left out.

use super::rust::{path_name, split_path};
use super::rust_text::{self, Text, bound_of, generics, parameters};
use super::rust_values::{RustValue, closure_parameter, container, keeps_type, method_result};
use super::{HashMap, Ids, Imports, Index, NONE, Outcome, receiver_call};
use crate::domain::facts::{
    self, Binding, Ref, RefKind, RustValueKind, SourceIdentityKind, SymKind,
};
use crate::domain::graph::Confidence;
use crate::domain::role::Role;
use crate::domain::type_text::list;
use std::cell::{Cell, OnceCell, RefCell};

/// Values inside of values, and steps of one question.
const DEEPEST: u32 = 40;
const STEPS: u32 = 2_000;
/// Lines of one name that are looked at.
const LINES: usize = 64;

/// A line of `src/extract/rust_values.rs`.
#[derive(Clone, Copy)]
struct Line<'x> {
    line: u32,
    at: u32,
    from: u32,
    to: u32,
    kind: RustValueKind,
    pattern: &'x str,
    value: &'x str,
}

/// The names inside of a closure or block whose text is read.
struct Named<'e> {
    names: &'e [(&'e str, Option<String>)],
    outer: Option<&'e Named<'e>>,
}

struct Deeper<'e>(&'e Cell<u32>);

impl Drop for Deeper<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// Where an expression stands.
#[derive(Clone, Copy)]
struct Site<'e> {
    scope: Option<u32>,
    line: u32,
    byte: u32,
    names: Option<&'e Named<'e>>,
}

/// An argument of a call: its value, or the parameters and the body of a closure.
struct Argument<'t> {
    value: Option<String>,
    closure: Option<(&'t str, &'t str)>,
}

struct Arguments<'t> {
    given: Vec<Argument<'t>>,
    /// The text ends inside of the brackets, where the closure stands that is asked for.
    open: bool,
}

/// Where a type is written: its file, the symbol around it, what `Self` and its parameters are.
#[derive(Clone, Copy)]
struct Written<'e> {
    file: u32,
    scope: Option<u32>,
    this: Option<&'e str>,
    variables: &'e [(String, String)],
}

pub(super) struct RustFlow<'x, 'a> {
    index: &'x Index<'a>,
    file: u32,
    imports: &'x Imports,
    references: &'x [Ref],
    lines: Vec<Line<'a>>,
    names: HashMap<&'a str, Vec<u32>>,
    /// The first arguments of calls through a path, by the place of the name.
    given: HashMap<u32, u32>,
    /// The type of the first parameter of a method, for the choice between many `impl From<..>`.
    taken: RefCell<HashMap<u32, Option<String>>>,
    /// The function around the call that is asked for.
    around: Cell<Option<u32>>,
    /// The calls of the file by their place.
    calls: OnceCell<HashMap<u32, u32>>,
    values: RefCell<HashMap<(u32, &'a str), Option<String>>>,
    called: RefCell<HashMap<u32, Option<String>>>,
    /// What the names hold that the readers bound, by their place.
    bindings: RefCell<HashMap<(u32, &'a str), Option<String>>>,
    /// What the closure takes at the open end of a text.
    asked: RefCell<Option<Vec<String>>>,
    depth: Cell<u32>,
    steps: Cell<u32>,
    limited: Cell<bool>,
}

fn known(value: String) -> Option<String> {
    (value != "_" && !value.is_empty() && !value.starts_with(UNDECLARED)).then_some(value)
}

/// Before the name of a type argument that nothing declares, as a macro makes it:
/// `Call<~Prepare>`. Only the choice between `impl` blocks reads it, all else is unknown.
const UNDECLARED: char = '~';

const PRIMITIVES: [&str; 17] = [
    "bool", "char", "f32", "f64", "i8", "i16", "i32", "i64", "i128", "isize", "str", "u8", "u16",
    "u32", "u64", "u128", "usize",
];

/// The name that the `impl` blocks of a type of the language or another crate have for it.
fn foreign(value: &str) -> Option<&str> {
    let name = split(value).0;
    (!name.is_empty() && name != "_" && !name.starts_with(['#', '$', '(', '[', UNDECLARED]))
        .then_some(name)
}

/// Whether an argument can be handed to a parameter; `_` says nothing.
fn fits(parameter: &str, argument: &str) -> bool {
    let open = |value: &str| value == "_" || value.starts_with(UNDECLARED);
    if parameter == argument || open(parameter) || open(argument) {
        return true;
    }
    // A number without a type is what is asked for.
    if argument == "i32" && rust_text::INTEGERS.contains(&parameter) {
        return true;
    }
    let inner = |text: &'_ str| -> Option<String> {
        Some(text.strip_prefix('[')?.strip_suffix(']')?.to_owned())
    };
    if let (Some(one), Some(other)) = (inner(parameter), inner(argument)) {
        return fits(&one, &other);
    }
    let ((head, parts), (other, given)) = (split(parameter), split(argument));
    head == other
        && !head.starts_with(['[', '('])
        && parts
            .iter()
            .zip(&given)
            .all(|(one, other)| fits(one, other))
}

/// Before another trait of a type parameter: `#7<+ = #9>` of `T: Read + Write`.
const ALSO: &str = "+ = ";

fn is_word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn class_of(value: &str) -> Option<u32> {
    let digits = value.strip_prefix('#')?;
    digits.split('<').next()?.parse().ok()
}

/// The head and the arguments of `Option<#7>`.
fn split(value: &str) -> (&str, Vec<&str>) {
    match value.split_once('<') {
        Some((head, inner)) if !head.contains(['(', '[']) => {
            (head, inner.strip_suffix('>').map(list).unwrap_or_default())
        }
        _ => (value, Vec::new()),
    }
}

/// `value` with the parts of `other` where it says nothing.
fn filled(value: &str, other: &str) -> String {
    if value == "_" || value == other {
        return other.to_owned();
    }
    let inner = |text: &'_ str| -> Option<(String, String, Vec<String>)> {
        let owned = |parts: Vec<&str>| parts.into_iter().map(str::to_owned).collect();
        if let Some(inner) = text
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            return Some(("[".to_owned(), "]".to_owned(), owned(vec![inner])));
        }
        if let Some(inner) = text
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
        {
            return Some(("(".to_owned(), ")".to_owned(), owned(list(inner))));
        }
        let (head, arguments) = split(text);
        (!arguments.is_empty()).then(|| (format!("{head}<"), ">".to_owned(), owned(arguments)))
    };
    match (inner(value), inner(other)) {
        (Some((open, close, left)), Some((same, _, right)))
            if open == same && left.len() == right.len() =>
        {
            let parts: Vec<String> = left
                .iter()
                .zip(&right)
                .map(|(left, right)| filled(left, right))
                .collect();
            format!("{open}{}{close}", parts.join(","))
        }
        _ => value.to_owned(),
    }
}

/// What the variables `$T` of `pattern` stand for in `value`.
fn matched(pattern: &str, value: &str, found: &mut Vec<(String, String)>) {
    if value == "_" || value.is_empty() {
        return;
    }
    if let Some(name) = pattern.strip_prefix('$') {
        if name.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
            match found.iter_mut().find(|(known, _)| known == name) {
                Some((_, known)) => *known = filled(known, value),
                None => found.push((name.to_owned(), value.to_owned())),
            }
        }
        return;
    }
    if let (Some((takes, gives)), Some((given_takes, given))) =
        (rust_text::function(pattern), rust_text::function(value))
    {
        for (take, given) in takes.iter().zip(&given_takes) {
            matched(take, given, found);
        }
        matched(gives, given, found);
        return;
    }
    if let (Some(pattern), Some(value)) = (item_of(pattern), item_of(value))
        && !(pattern.starts_with('(') && !value.starts_with('('))
    {
        matched(&pattern, &value, found);
        return;
    }
    let bracketed = |text: &str| {
        text.strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            .map(|inner| {
                list(inner)
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
    };
    if let (Some(patterns), Some(values)) = (bracketed(pattern), bracketed(value)) {
        for (pattern, value) in patterns.iter().zip(&values) {
            matched(pattern, value, found);
        }
        return;
    }
    let ((head, patterns), (same, values)) = (split(pattern), split(value));
    if head == same {
        for (pattern, value) in patterns.iter().zip(&values) {
            matched(pattern, value, found);
        }
    }
}

/// What a loop over a standard value gives.
fn item_of(value: &str) -> Option<String> {
    if class_of(value).is_some() || matches!(split(value).0, "Option" | "Result") {
        return None;
    }
    super::rust_values::item(value)
}

/// Standard types that hold one value and hand it out.
fn is_cell(head: &str) -> bool {
    matches!(
        head,
        "RefCell" | "Cell" | "UnsafeCell" | "OnceCell" | "ArcSwap"
    )
}

impl<'x, 'a> RustFlow<'x, 'a> {
    pub(super) fn new(
        index: &'x Index<'a>,
        file: u32,
        imports: &'x Imports,
        references: &'x [Ref],
    ) -> Self {
        let text = index
            .facts(file)
            .and_then(|facts| facts.source_identity(SourceIdentityKind::WrittenLocals, 0));
        let mut lines = Vec::new();
        let mut names: HashMap<&'a str, Vec<u32>> = HashMap::default();
        let mut given: HashMap<u32, u32> = HashMap::default();
        for text in text.unwrap_or_default().lines() {
            let mut parts = text.splitn(7, '\t');
            let mut number = || parts.next()?.parse::<u32>().ok();
            let (Some(line), Some(at), Some(from), Some(to)) =
                (number(), number(), number(), number())
            else {
                continue;
            };
            let (Some(kind), Some(pattern), Some(value)) = (
                parts.next().and_then(RustValueKind::of),
                parts.next(),
                parts.next(),
            ) else {
                continue;
            };
            let index = lines.len() as u32;
            if kind == RustValueKind::Given {
                given.insert(at, index);
            }
            for name in rust_text::names(pattern) {
                let of = names.entry(name).or_default();
                if of.last() != Some(&index) {
                    of.push(index);
                }
            }
            lines.push(Line {
                line,
                at,
                from,
                to,
                kind,
                pattern,
                value,
            });
        }
        Self {
            index,
            file,
            imports,
            references,
            lines,
            names,
            given,
            taken: RefCell::default(),
            around: Cell::new(None),
            calls: OnceCell::new(),
            values: RefCell::default(),
            called: RefCell::default(),
            bindings: RefCell::default(),
            asked: RefCell::default(),
            depth: Cell::new(0),
            steps: Cell::new(0),
            limited: Cell::new(false),
        }
    }

    /// Recover the receiver shape before choosing between implementations on one type.
    pub(super) fn narrowed(&self, reference: &Ref, before: &Outcome) -> Option<Outcome> {
        let Outcome::Targets(known, confidence) = before else {
            return None;
        };
        if let &[(target, _)] = known.as_slice() {
            return self.borrowed_method(reference, target);
        }
        if known.is_empty() {
            return None;
        }
        let found = self.outcome(reference)?;
        let Outcome::Targets(targets, _) = &found else {
            return None;
        };
        let part: super::Targets = known
            .iter()
            .filter(|(known, _)| targets.iter().any(|(target, _)| target == known))
            .copied()
            .collect();
        (!part.is_empty() && part.len() == targets.len() && part.len() < known.len())
            .then_some(Outcome::Targets(part, *confidence))
    }

    /// In an impl for &T, calling a method on &Self tries &&T before &T.
    /// The ordinary member lookup already preferred the inherent method on T.
    fn borrowed_method(&self, reference: &Ref, target: u32) -> Option<Outcome> {
        let receiver = reference.qualifier.as_deref()?;
        if !is_word(receiver) || self.index.by_name.get(reference.name.as_str())?.len() < 2 {
            return None;
        }
        let index = self.index;
        let caller = index.base[self.file as usize] + reference.scope?;
        let block = index.rust_trait_block(caller)?;
        if block.borrows == 0
            || block.parameter
            || index.rust_owner(target)? != block.owner.as_str()
            || index.rust_trait_of(target).is_some()
        {
            return None;
        }
        let depth = if receiver == "self" {
            self.receiver_depth(caller)?
        } else {
            let written = self.parameter_type(reference, receiver)?;
            if written.trim_start_matches('&') != "Self" {
                return None;
            }
            block.borrows + written.len() - "Self".len()
        };
        if depth < 2 {
            return None;
        }
        let owners = index.rust_owner_of(caller)?;
        let &[owner] = owners.as_slice() else {
            return None;
        };
        let methods = index.members_direct(owner, reference.name.as_str());
        if !methods.contains(&target) {
            return None;
        }
        let visible = |name: &str| {
            let Some(traits) = index.by_name.get(name) else {
                return false;
            };
            traits.iter().any(|&id| {
                index.symbols[id as usize].kind == SymKind::Trait
                    && index.rust_item_module(self.file, id)
                        == index.rust_item_module(self.file, caller)
                    && index.rust_trait_in_scope(self.file, self.imports, id)
            })
        };
        let mut direct = methods.into_iter().filter(|&method| {
            self.receiver_depth(method) == Some(depth)
                && index.rust_parameter_count(method) == Some((usize::from(reference.arity), true))
                && index.rust_trait_of(method).is_some_and(visible)
        });
        let only = direct.next()?;
        direct
            .next()
            .is_none()
            .then(|| super::pick(&[only], Confidence::Inferred))
    }

    fn parameter_type(&self, reference: &Ref, receiver: &str) -> Option<&str> {
        if self.line_of(receiver, reference.byte).is_some() {
            return None;
        }
        let caller = self.index.base[self.file as usize] + reference.scope?;
        parameters(self.index.header(caller))
            .into_iter()
            .find_map(|(name, written)| (name == receiver).then_some(written))
    }

    /// The method that a call on a value runs, when the type of the value tells it.
    pub(super) fn outcome(&self, reference: &Ref) -> Option<Outcome> {
        let name = reference.name.as_str();
        let callable = |&&symbol: &&u32| self.index.symbols[symbol as usize].kind.is_callable();
        self.index.by_name.get(name)?.iter().find(callable)?;
        self.steps.set(0);
        self.limited.set(false);
        self.around.set(reference.scope);
        let qualifier = reference.qualifier.as_deref()?;
        if rust_text::is_path(qualifier) {
            // `Row::from(1)` and `mem::take(row)` name a type and a module, no value.
            let last = path_name(qualifier);
            let is_constant = !last.contains(|ch: char| ch.is_ascii_lowercase());
            let is_local = last.len() == qualifier.len()
                && !last.starts_with(|ch: char| ch.is_ascii_uppercase())
                && (last == "self" || self.is_local(last, reference));
            if !is_constant && !is_local {
                return None;
            }
        }
        if qualifier == "self"
            && let Some(found) = self.unnamed(reference)
        {
            return Some(found);
        }
        let Some(value) = self.receiver(reference) else {
            return self.extended(reference);
        };
        self.behind(value)
            .into_iter()
            .find_map(|value| match class_of(&value) {
                Some(class) => self.found(&value, class, name),
                None => self
                    .implemented(&value, name)
                    .or_else(|| self.added(&value, name, reference)),
            })
            .or_else(|| {
                // `self.into_service()` in `impl<H: Handler> HandlerExt for H`.
                let base = self.index.base[self.file as usize];
                let around = reference.scope.filter(|_| qualifier == "self")?;
                let method = self.beside(name, base + around)?;
                rust_text::takes_self(self.index.header(method))
                    .then(|| super::pick(&[method], Confidence::Inferred))
            })
    }

    /// `self.take(1)` in `impl Source for [u8]`: the methods of such a block have no owner, its own
    /// are the nearest of that name.
    fn unnamed(&self, reference: &Ref) -> Option<Outcome> {
        let symbols = &self.index.symbols;
        let around = reference.scope? + self.index.base[self.file as usize];
        let of_block = |method: u32| {
            let record = &symbols[method as usize];
            record.file == self.file
                && record.kind == SymKind::Method
                && record.parent == symbols[around as usize].parent
                && self.index.rust_owner(method) == Some("")
        };
        if !of_block(around) {
            return None;
        }
        let line = symbols[around as usize].line;
        let known = self
            .index
            .by_name
            .get(reference.name.as_str())?
            .iter()
            .copied();
        let nearest = known
            .filter(|&method| of_block(method))
            .min_by_key(|&method| symbols[method as usize].line.abs_diff(line));
        nearest.map(|method| super::pick(&[method], Confidence::Inferred))
    }

    /// `self.find(*token)` can call a sibling implementation of the same trait
    /// on the same type. Compare the argument before erasing references and
    /// array lengths, which otherwise make that call look recursive.
    fn delegated(&self, reference: &Ref) -> Option<Outcome> {
        let around = self.index.base[self.file as usize] + reference.scope?;
        let caller = &self.index.symbols[around as usize];
        if caller.name != reference.name || reference.arity != 1 {
            return None;
        }
        let block = self.index.rust_trait_block(around)?;
        let owner = block.owner.as_str();
        if !owner.starts_with('[') && !PRIMITIVES.contains(&owner) {
            return None;
        }
        let argument = self.lines[*self.given.get(&reference.byte)? as usize].value;
        let params = parameters(self.index.header(around));
        let &[(name, written)] = params.as_slice() else {
            return None;
        };
        let inner = rust_text::pointee(written);
        if self.line_of(name, reference.byte).is_some() {
            return None;
        }
        let converted;
        let (borrowed, wanted) = if argument.strip_prefix('*') == Some(name)
            && written.starts_with('&')
            && !written[1..].contains('&')
            && (PRIMITIVES.contains(&inner) || inner == "Self" && PRIMITIVES.contains(&owner))
        {
            (false, inner)
        } else if argument
            .strip_prefix('&')
            .and_then(|arg| arg.strip_suffix("[..]"))
            == Some(name)
            && let Some((element, _)) = inner.strip_prefix('[')?.split_once(';')
        {
            converted = format!("[{}]", element.trim());
            (true, converted.as_str())
        } else if inner == "str" && argument.strip_suffix(".as_bytes()") == Some(name) {
            (true, "[u8]")
        } else {
            return None;
        };
        let mut candidates =
            self.index
                .by_name
                .get(reference.name.as_str())?
                .iter()
                .copied()
                .filter(|&method| {
                    let item = &self.index.symbols[method as usize];
                    if item.file != self.file
                        || item.parent != caller.parent
                        || item.kind != SymKind::Method
                        || !self.index.rust_trait_block(method).is_some_and(|other| {
                            other.name == block.name && other.owner == block.owner
                        })
                    {
                        return false;
                    }
                    let params = parameters(self.index.header(method));
                    let &[(_, taken)] = params.as_slice() else {
                        return false;
                    };
                    if borrowed {
                        taken.starts_with('&')
                            && !taken[1..].contains('&')
                            && !taken.contains("mut ")
                            && rust_text::pointee(taken) == wanted
                    } else {
                        taken == wanted
                    }
                });
        let only = candidates.next()?;
        (only != around && candidates.next().is_none())
            .then(|| super::pick(&[only], Confidence::Inferred))
    }

    /// The `impl` that a call through a path runs, when its first argument or the type in front
    /// tells more than the names: `Shape::area(&row)`, `<Row as Shape>::area(row)`,
    /// `u16::from(port)`, `R::rows(self)` with `R: Shape`.
    pub(super) fn path_outcome(&self, reference: &Ref, before: &Outcome) -> Option<Outcome> {
        let qualifier = reference.qualifier.as_deref()?;
        let cast = qualifier
            .strip_prefix('<')
            .and_then(|rest| rest.strip_suffix('>'))
            .and_then(rust_text::cast);
        if cast.is_none() && !rust_text::is_path(qualifier) {
            return None;
        }
        let name = reference.name.as_str();
        let callable = |&&symbol: &&u32| self.index.symbols[symbol as usize].kind.is_callable();
        self.index.by_name.get(name)?.iter().find(callable)?;
        let line = self.given.get(&reference.byte).copied();
        let line = line.map(|line| self.lines[line as usize]);
        let line = line.filter(|line| line.pattern != ".");
        self.steps.set(0);
        self.limited.set(false);
        self.around.set(reference.scope);
        let site = Site {
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
            names: None,
        };
        if qualifier == "self"
            && let Some(target) = self.delegated(reference)
        {
            return Some(target);
        }
        let last = |path: &'_ str| -> String { crate::extract::engine::type_name(path) };
        if let Some((written, bound)) = cast {
            let value = self.plain(written, self.here(site), 0);
            let found = self.of_trait(&value, &last(bound), name, Confidence::Exact, None);
            // `<T as Shape>::area(..)`: what `T` is stays open.
            return found.or_else(|| {
                let traits = self.index.resolve_type(
                    self.file,
                    Some(self.imports),
                    site.scope,
                    &last(bound),
                );
                self.index.rust_dispatched(&traits?.0, name, false)
            });
        }
        let parts = split_path(qualifier);
        let head = parts.map_or(qualifier, |(_, name)| name);
        if !head.starts_with(|ch: char| ch.is_alphabetic()) {
            return None;
        }
        let base = self.index.base[self.file as usize];
        let test = self.index.input.files[self.file as usize].role == Role::Test
            || site
                .scope
                .is_some_and(|scope| self.index.is_test(base + scope));
        if head == qualifier
            && let Some(traits) = self.index.rust_owner_bound(self.file, site.scope, head)
        {
            return self.index.rust_dispatched(&traits, name, test);
        }
        // `I::Bound::least()` with `I: Interval`: the trait that bounds the associated type.
        if let Some((value, _)) = parts
            && (value == "Self"
                || self
                    .index
                    .rust_owner_bound(self.file, site.scope, value)
                    .is_some())
            && let Some(class) = class_of(&self.plain(qualifier, self.here(site), 0))
        {
            return match self.index.symbols[class as usize].kind {
                SymKind::Trait => self.index.rust_dispatched(&[class], name, test),
                _ => self.index.chain_targets(&[class], name),
            };
        }
        if qualifier == "Self"
            && let Some(method) = self.beside(name, base + site.scope?)
        {
            return Some(super::pick(&[method], Confidence::Inferred));
        }
        if head == qualifier
            && matches!(before, Outcome::Unresolved | Outcome::Ambiguous)
            && let Some(found) = self.of_each_alias(head, name, site)
        {
            return Some(found);
        }
        let line = line?;
        if line.pattern == "::"
            && let Some(scope) = site.scope
            && let Some(method) = self.returned_factory(qualifier, name, base + scope, before)
        {
            return Some(super::pick(&[method], Confidence::Inferred));
        }
        if name == "new" || line.pattern == "::" && line.value.is_empty() {
            return None;
        }
        if qualifier == "Default" && name == "default" {
            let wanted = self.wanted(line, site)?;
            return self.of_trait(&wanted, "Default", name, Confidence::Inferred, None);
        }
        let own = matches!(
            line.value,
            "self" | "&self" | "*self" | "&mut self" | "&*self"
        );
        let argument = self.expression(&mut Text::new(line.value), site, true)?;
        let targets = match before {
            Outcome::Targets(targets, _) => targets.as_slice(),
            _ => &[],
        };
        let symbols = &self.index.symbols;
        // `Shape::area(..)`: a trait of the project or of another crate stands in front.
        let of_trait = |target: u32| {
            let parent = symbols[target as usize].parent;
            parent != NONE && symbols[parent as usize].kind == SymKind::Trait
        };
        let project = targets.iter().any(|&(target, _)| {
            (target as usize) < symbols.len()
                && (of_trait(target) || self.index.rust_trait_of(target) == Some(head))
        });
        if project || targets.is_empty() {
            let confidence = match own {
                true => Confidence::Exact,
                false => Confidence::Inferred,
            };
            let found = self
                .behind(argument.clone())
                .into_iter()
                .find_map(|value| self.of_trait(&value, head, name, confidence, Some(line.value)));
            if found.is_some() {
                return found;
            }
        }
        if argument == "_" {
            return None;
        }
        // `Row::from(port)`: several `impl From<..>` of one type.
        let several: Ids = match targets.len() {
            0 => self.methods_of(head, name).collect(),
            // The others can come out of a macro.
            1 if !matches!(name, "from" | "try_from") => return None,
            _ => targets.iter().map(|&(target, _)| target).collect(),
        };
        let fitting: Ids = several
            .iter()
            .copied()
            .filter(|&method| {
                method < symbols.len() as u32
                    && self
                        .first_taken(method)
                        .is_some_and(|taken| fits(&taken, &argument))
            })
            .collect();
        if fitting.is_empty() {
            return (targets.len() == 1).then_some(Outcome::Unresolved);
        }
        let confidence = match (fitting.len(), before) {
            (1, Outcome::Targets(targets, known)) if targets.len() == 1 => *known,
            _ => Confidence::Inferred,
        };
        let found = fitting.iter().map(|&id| (id, confidence)).collect();
        Some(Outcome::Targets(found, confidence))
    }

    /// `Make::build(n)` returned by a sibling of `build` in the same impl.
    /// The trait declaration and both methods must agree on a result carrying Self.
    fn returned_factory(
        &self,
        qualifier: &str,
        name: &str,
        caller: u32,
        before: &Outcome,
    ) -> Option<u32> {
        let block = self.index.rust_trait_block(caller)?;
        if block.name != qualifier {
            return None;
        }
        let Outcome::Targets(targets, _) = before else {
            return None;
        };
        let &[(declared, _)] = targets.as_slice() else {
            return None;
        };
        let symbols = &self.index.symbols;
        let bound = symbols.get(symbols.get(declared as usize)?.parent as usize)?;
        // A result of Self does not decide the trait's generic arguments.
        if bound.kind != SymKind::Trait || bound.name != block.name || bound.signature.contains('<')
        {
            return None;
        }
        let result = *self.index.returns.get(&caller)?;
        // An alias like Out<T> = <T as Project>::Value can erase T.
        let (wrapper, arguments) = split(result);
        if self.index.returns.get(&declared) != Some(&result)
            || !(result == "Self"
                || matches!(wrapper, "Result" | "Option")
                    && arguments.first() == Some(&"Self")
                    && !self.index.by_name.get(wrapper).is_some_and(|ids| {
                        ids.iter()
                            .any(|&id| symbols[id as usize].kind == SymKind::Alias)
                    }))
        {
            return None;
        }
        let method = self.in_block(name, caller, block)?;
        (self.index.returns.get(&method) == Some(&result)).then_some(method)
    }

    /// `Self::limits()` in `impl Float for f32`: the function of the same block.
    fn beside(&self, name: &str, around: u32) -> Option<u32> {
        let symbols = &self.index.symbols;
        let block = self.index.rust_trait_block(around)?;
        let owner = self.index.rust_owner(around)?;
        let named = self.index.by_name.get(owner).into_iter().flatten();
        if named.copied().any(|id| symbols[id as usize].kind.is_type())
            && !self.index.rust_owner_is_parameter(around, owner)
        {
            return None;
        }
        self.in_block(name, around, block)
    }

    fn in_block(&self, name: &str, around: u32, block: &super::rust::ImplTrait) -> Option<u32> {
        let symbols = &self.index.symbols;
        let owner = self.index.rust_owner(around)?;
        let of_block = |method: &u32| {
            symbols[*method as usize].file == self.file
                && symbols[*method as usize].kind.is_callable()
                && self.index.rust_owner(*method) == Some(owner)
                && self.index.rust_trait_block(*method) == Some(block)
        };
        let mut methods = self
            .index
            .by_name
            .get(name)?
            .iter()
            .copied()
            .filter(of_block);
        methods.next().filter(|_| methods.next().is_none())
    }

    /// `Inner::seed()` with one `type Inner = ..;` for each platform.
    fn of_each_alias(&self, head: &str, name: &str, site: Site<'_>) -> Option<Outcome> {
        let (types, _) =
            self.index
                .resolve_type(self.file, Some(self.imports), site.scope, head)?;
        let alias = |id: &u32| self.index.symbols[*id as usize].kind == SymKind::Alias;
        if types.len() < 2 || !types.iter().all(alias) {
            return None;
        }
        let mut found = Ids::new();
        for &alias in &types {
            let written =
                crate::domain::rust_text::aliased(&self.index.symbols[alias as usize].signature)?;
            let value = self.plain(written, self.written_in(alias, None, &[]), 0);
            found.extend(self.index.members(class_of(&value)?, name));
        }
        found.sort_unstable();
        found.dedup();
        let targets = found.iter().map(|&id| (id, Confidence::Inferred)).collect();
        (!found.is_empty()).then_some(Outcome::Targets(targets, Confidence::Inferred))
    }

    /// The function that a path names without a call: `S::Error::config`, `io::Error::message` of
    /// a trait of the project, `Data::from_path` with one form per platform.
    pub(super) fn path_value(&self, reference: &Ref) -> Option<Outcome> {
        let qualifier = reference.qualifier.as_deref()?;
        if !rust_text::is_path(qualifier) || !qualifier.contains(char::is_uppercase) {
            return None;
        }
        if let Some(found) = self.path_outcome(reference, &Outcome::Unresolved)
            && matches!(found, Outcome::Targets(..))
        {
            return Some(found);
        }
        let site = Site {
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
            names: None,
        };
        let value = self.plain(qualifier, self.here(site), 0);
        match class_of(&value) {
            Some(class) => self.found(&value, class, &reference.name),
            None => self
                .implemented(&value, &reference.name)
                .or_else(|| self.added(&value, &reference.name, reference))
                .or_else(|| {
                    // `io::Error::message` of `impl Message for io::Error`
                    let owner = path_name(qualifier);
                    let found: Ids = self.methods_of(owner, &reference.name).collect();
                    (found.len() == 1).then(|| super::pick(&found, Confidence::Inferred))
                }),
        }
    }

    fn first_taken(&self, method: u32) -> Option<String> {
        if let Some(known) = self.taken.borrow().get(&method) {
            return known.clone();
        }
        let parameters = rust_text::parameters(self.index.header(method));
        let taken = parameters.first().map(|(_, written)| {
            // This cache belongs to the method, not to one concrete slice.
            if rust_text::pointee(written) == "Self" && self.index.rust_list_owner(method).is_some()
            {
                return "Self".to_owned();
            }
            self.plain(written, self.written_in(method, None, &[]), 0)
        });
        self.taken.borrow_mut().insert(method, taken.clone());
        taken
    }

    /// What `Default::default()` has to give: `let row: Row =`, `Row { page: .. }`, the result.
    fn wanted(&self, line: Line<'_>, site: Site<'_>) -> Option<String> {
        if line.pattern == "default" {
            let scope = site.scope? + self.index.base[self.file as usize];
            let result = *self.index.returns.get(&scope)?;
            return known(self.plain(result, self.here(site), 0));
        }
        if line.value.is_empty() {
            return known(self.plain(line.pattern, self.here(site), 0));
        }
        let owner = known(self.plain(line.value, self.here(site), 0))?;
        self.field(&owner, line.pattern)
    }

    /// Whether the receiver is of the language or its library, so that a method of a type of the
    /// project, found by its name, is not meant: `text.len().max(1)`.
    pub(super) fn refutes(&self, reference: &Ref, targets: &[(u32, Confidence)]) -> bool {
        let Some(qualifier) = reference.qualifier.as_deref() else {
            return false;
        };
        let is_name = rust_text::is_path(qualifier);
        if is_name && (qualifier.contains("::") || !self.is_local(qualifier, reference)) {
            return false;
        }
        let of_project = |&(target, _): &(u32, Confidence)| {
            let owner = self.index.rust_owner(target).unwrap_or_default();
            let kinds = |wanted: fn(SymKind) -> bool| {
                let named = self.index.by_name.get(owner).into_iter().flatten();
                named
                    .copied()
                    .any(|id| wanted(self.index.symbols[id as usize].kind))
            };
            // A trait can be implemented for any type.
            (target as usize) < self.index.symbols.len()
                && kinds(SymKind::is_type)
                && !kinds(|kind| kind == SymKind::Trait)
        };
        if !targets.iter().all(of_project) {
            return false;
        }
        self.steps.set(0);
        self.limited.set(false);
        self.around.set(reference.scope);
        let Some(value) = self.receiver(reference) else {
            return false;
        };
        let head = split(&value).0;
        value.starts_with(['[', '('])
            || PRIMITIVES.contains(&head)
            || matches!(
                head,
                "String"
                    | "Option"
                    | "Result"
                    | "Iterator"
                    | "HashMap"
                    | "BTreeMap"
                    | "HashSet"
                    | "BTreeSet"
            )
    }

    /// The callables `name` in the `impl` blocks of a type that the project does not declare.
    fn methods_of<'s>(&'s self, owner: &'s str, name: &str) -> impl Iterator<Item = u32> + 's {
        let known = self.index.by_name.get(name).into_iter().flatten().copied();
        // A type of the project that has the name is another one.
        let taken = self.index.by_name.get(owner).is_some_and(|named| {
            named
                .iter()
                .any(|&id| self.index.symbols[id as usize].kind.is_type())
        });
        known.filter(move |&method| {
            self.index.symbols[method as usize].kind.is_callable()
                && self
                    .index
                    .rust_owner(method)
                    .is_some_and(|known| match split_path(known) {
                        Some((_, last)) => last == owner,
                        None => known == owner && !taken,
                    })
        })
    }

    /// The method `name` of `impl TRAIT for` the type of a value.
    fn of_trait(
        &self,
        value: &str,
        name_of_trait: &str,
        name: &str,
        confidence: Confidence,
        argument: Option<&str>,
    ) -> Option<Outcome> {
        let of_trait = |method: &u32| self.index.rust_trait_of(*method) == Some(name_of_trait);
        let mut found: Ids = match class_of(value) {
            Some(class) => {
                let all = self.index.members_direct(class, name);
                all.into_iter().filter(of_trait).collect()
            }
            None => self
                .methods_of(foreign(value)?, name)
                .filter(of_trait)
                .collect(),
        };
        // A direct scalar literal fixes the reference depth that ordinary value flow erases.
        if found.len() > 1
            && let Some(argument) = argument
        {
            let scalar = argument.trim_start_matches('&');
            let mut text = Text::new(scalar);
            if text.literal() == Some(value) && text.is_empty() && !matches!(value, "str" | "[u8]")
            {
                let depth = argument.len() - scalar.len();
                found.retain(|&mut method| self.receiver_depth(method).is_none_or(|n| n == depth));
            }
        }
        match found.as_slice() {
            [] => None,
            [_] => Some(super::pick(&found, confidence)),
            // `impl Shape for str` and `impl Shape for &str`.
            several => Some(Outcome::Targets(
                several
                    .iter()
                    .map(|&id| (id, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            )),
        }
    }

    /// An implementation for &T taking &self needs &&T.
    fn receiver_depth(&self, method: u32) -> Option<usize> {
        let block = self.index.rust_trait_block(method)?;
        let receiver = rust_text::parameter_list(self.index.header(method));
        match *receiver.first()? {
            "self" | "mut self" => Some(block.borrows),
            "&self" | "&mut self" => Some(block.borrows + 1),
            _ => None,
        }
    }

    /// The method that a trait of the project adds to a type of the language or another crate:
    /// `self.size()` in `impl Size for [u8]`, `text.width()` of a `str`. A default method counts
    /// where the trait is implemented for the type.
    fn added(&self, value: &str, name: &str, reference: &Ref) -> Option<Outcome> {
        // `text[1..]`: which `impl Index` runs depends on what stands in the brackets.
        if matches!(name, "index" | "index_mut") {
            return None;
        }
        let list = value.starts_with('[');
        let owner = if list { value } else { foreign(value)? };
        let mut found: Ids = if list {
            self.methods_of_list(value, name).collect()
        } else {
            self.methods_of(owner, name).collect()
        };
        // `(*self).size()` in `impl Size for &u8` is the one of `u8`.
        let base = self.index.base[self.file as usize];
        let around = reference.scope.map_or(NONE, |scope| scope + base);
        let behind_self = matches!(reference.qualifier.as_deref(), Some("(*self)" | "(**self)"));
        if found.len() > 1 && behind_self {
            found.retain(|&mut method| method != around);
        }
        let stated = (list && found.len() > 1)
            .then(|| self.list_receiver(reference))
            .flatten();
        if let Some(written) = stated {
            let fixed = |list: &str| {
                let inner = list.strip_prefix('[').unwrap_or(list);
                let inner = inner.strip_suffix(']').unwrap_or(inner).trim();
                inner.contains(';') && rust_text::element(inner) != inner
            };
            let array = fixed(rust_text::pointee(written));
            let matching: Ids = found
                .iter()
                .copied()
                .filter(|&method| {
                    self.index
                        .rust_list_owner(method)
                        .is_some_and(|owner| fixed(owner) == array)
                })
                .collect();
            if !matching.is_empty() || !array {
                found = matching;
            }
        }
        if found.len() > 1 {
            self.fitting(&mut found, reference, value);
        }
        // A string literal and a borrowed range have one borrow. Try that
        // receiver before Rust adds a second borrow for a method call.
        if found.len() > 1
            && (list || value == "str")
            && let Some(name) = reference.qualifier.as_deref()
            && (stated.is_some_and(|text| {
                text.split_once('[')
                    .is_some_and(|(prefix, _)| prefix.matches('&').count() == 1)
            }) || self.line_of(name, reference.byte).is_some_and(|number| {
                let line = self.lines[number as usize];
                line.pattern == name
                    && (line.value == "\"\""
                        || line
                            .value
                            .strip_prefix('&')
                            .and_then(|v| v.strip_suffix(']'))
                            .and_then(|v| v.rsplit_once('['))
                            .is_some_and(|(_, index)| rust_text::is_range(index)))
            }))
        {
            let direct: Ids = found
                .iter()
                .copied()
                .filter(|&method| self.receiver_depth(method).is_none_or(|depth| depth == 1))
                .collect();
            if direct
                .iter()
                .any(|&method| self.receiver_depth(method) == Some(1))
            {
                found = direct;
            }
        }
        // Several applicable slice impls can still agree on a single trait.
        let common = found
            .first()
            .filter(|_| list && found.len() > 1)
            .and_then(|&method| self.index.rust_trait_of(method))
            .filter(|&bound| {
                found
                    .iter()
                    .all(|&method| self.index.rust_trait_of(method) == Some(bound))
            });
        if found.len() > 1 {
            // Two traits, or `&[u8]` and `[u8]`: the `impl` around the call has the nearest.
            let around = reference.scope? + self.index.base[self.file as usize];
            let near = self.index.rust_trait_of(around);
            found.retain(|&mut method| {
                self.index.rust_trait_of(method) == near
                    && self.index.symbols[method as usize].file == self.file
            });
            let line = self.index.symbols[around as usize].line;
            if let Some(&nearest) = found
                .iter()
                .min_by_key(|&&method| self.index.symbols[method as usize].line.abs_diff(line))
            {
                found = smallvec::smallvec![nearest];
            }
        }
        if found.is_empty() {
            let declared = self.index.by_name.get(name)?.iter().copied();
            found = declared
                .filter(|&method| {
                    let parent = self.index.symbols[method as usize].parent;
                    parent != NONE
                        && self.index.symbols[parent as usize].kind == SymKind::Trait
                        && if list {
                            common == Some(self.index.symbols[parent as usize].name.as_str())
                        } else {
                            self.index.rust_implements(
                                self.index.symbols[parent as usize].name.as_str(),
                                owner,
                            )
                        }
                })
                .collect();
        }
        match found.as_slice() {
            [_] => Some(super::pick(&found, Confidence::Inferred)),
            _ => None,
        }
    }

    /// A declared list can tell a fixed array from a slice even after value flow erased its length.
    fn list_receiver(&self, reference: &Ref) -> Option<&str> {
        let receiver = reference.qualifier.as_deref()?;
        let written = if let Some(field) = receiver.strip_prefix("self.") {
            let owners = self.index.owner_type(self.file, reference.scope)?;
            let &[owner] = owners.as_slice() else {
                return None;
            };
            *self.index.field_types.get(&(owner, field))?
        } else {
            self.parameter_type(reference, receiver)?
        };
        let written = written
            .strip_prefix(facts::FULL_TYPE_PREFIX)
            .unwrap_or(written);
        let list = rust_text::pointee(written);
        (list.starts_with('[') && list.ends_with(']')).then_some(written)
    }

    /// The methods `name` of `impl Shape for [Row]` for a list.
    fn methods_of_list<'s>(&'s self, value: &'s str, name: &str) -> impl Iterator<Item = u32> + 's {
        let known = self.index.by_name.get(name).into_iter().flatten().copied();
        known.filter(move |&method| {
            self.index.symbols[method as usize].kind.is_callable()
                && self.index.rust_list_owner(method).is_some_and(|written| {
                    fits(
                        &self.plain(written, self.written_in(method, None, &[]), 0),
                        value,
                    )
                })
        })
    }

    /// Leaves the methods whose first parameter takes the first argument of the call:
    /// `find(text)` of `impl Find<&str>` and `impl Find<char>` for one type.
    fn fitting(&self, methods: &mut Ids, reference: &Ref, receiver: &str) {
        let Some(&line) = self.given.get(&reference.byte) else {
            return;
        };
        let site = Site {
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
            names: None,
        };
        let value = self.lines[line as usize].value;
        let Some(argument) = self.expression(&mut Text::new(value), site, true) else {
            return;
        };
        let mut taking = Ids::new();
        let mut exact = Ids::new();
        for &method in methods.iter() {
            let Some(taken) = self.first_taken(method) else {
                continue;
            };
            let parameter = if taken == "Self" {
                receiver
            } else {
                taken.as_str()
            };
            if fits(parameter, &argument) {
                taking.push(method);
                if parameter == argument && receiver == argument && !argument.contains('_') {
                    exact.push(method);
                }
            }
        }
        // The value reader also treats arrays as lists. Require evidence of
        // a slice before preferring Self to an unknown associated type.
        if taking.len() > 1
            && receiver.starts_with('[')
            && let &[only] = exact.as_slice()
            && let Some(bound) = self.index.rust_trait_of(only)
            && taking
                .iter()
                .all(|&method| self.index.rust_trait_of(method) == Some(bound))
            && self.borrowed_slice(value, site)
        {
            taking = exact;
        }
        if !taking.is_empty() {
            *methods = taking;
        }
    }

    fn borrowed_slice(&self, value: &str, site: Site<'_>) -> bool {
        let Some((base, member)) = value.strip_prefix('&').and_then(|v| v.rsplit_once('.')) else {
            return false;
        };
        let Some(owner) = self.name(base, site) else {
            return false;
        };
        let written = if let Some(method) = member.strip_suffix("()") {
            if matches!(owner.as_str(), "str" | "String") && method == "as_bytes" {
                return true;
            }
            self.method_named(&owner, method)
                .and_then(|target| self.index.returns.get(&target).copied())
        } else {
            class_of(&owner).and_then(|class| self.index.field_types.get(&(class, member)).copied())
        };
        written.is_some_and(|text| {
            let text = text.strip_prefix(facts::FULL_TYPE_PREFIX).unwrap_or(text);
            text.starts_with('&')
                && rust_text::pointee(text).starts_with('[')
                && !text.contains(';')
        })
    }

    /// The method that a trait of the project gives to all types with another one:
    /// `rng.sample(row)` with `R: Rng`, `trait RngExt: Rng` and `impl<R: Rng> RngExt for R {}`.
    fn extended(&self, reference: &Ref) -> Option<Outcome> {
        let name = reference.qualifier.as_deref().filter(|it| is_word(it))?;
        let index = self.index;
        let symbols = &index.symbols;
        let candidates: Ids = index
            .by_name
            .get(reference.name.as_str())?
            .iter()
            .copied()
            .filter(|&method| {
                let parent = symbols[method as usize].parent;
                parent != NONE && index.rust_extension_traits.contains(&parent)
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let bounds = self.bounds_of_name(name, reference)?;
        let last = |path: &'_ str| -> String {
            let path = path.split('<').next().unwrap_or(path).trim();
            path_name(path).to_owned()
        };
        let bounds: Vec<String> = bounds.iter().map(|bound| last(bound)).collect();
        let found: Ids = candidates
            .into_iter()
            .filter(|&method| {
                let header = index.header(symbols[method as usize].parent);
                let above = header.split_once(':').map_or("", |(_, above)| above);
                let above = above.split(['{', ';']).next().unwrap_or(above);
                let above = above.split(" where ").next().unwrap_or(above);
                above.split('+').any(|one| bounds.contains(&last(one)))
            })
            .collect();
        match found.as_slice() {
            [_] => Some(super::pick(&found, Confidence::Inferred)),
            _ => None,
        }
    }

    /// The traits that a name in front of a call is bound by: `rng: &mut R` with `R: Rng`,
    /// `rng: impl Rng`, `let rng = make();` with `fn make() -> impl Rng`.
    fn bounds_of_name(&self, name: &str, reference: &Ref) -> Option<Vec<String>> {
        let site = Site {
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
            names: None,
        };
        let stated = |written: &str| -> Option<Vec<String>> {
            let (_, bounds) = written.split_once("impl ").filter(|(front, _)| {
                front
                    .trim_start_matches(['&', ' '])
                    .trim_start_matches("mut")
                    .trim()
                    .is_empty()
            })?;
            Some(
                bounds
                    .split('+')
                    .map(|bound| bound.trim().to_owned())
                    .collect(),
            )
        };
        if let Some(line) = self.line_of(name, reference.byte)
            && let line = self.lines[line as usize]
            && let Some((path, _)) = line.value.split_once('(')
            && rust_text::is_path(path)
            && let Outcome::Targets(targets, _) = self.resolve(path, site, RefKind::Call)
            && let Some(&(target, _)) = targets.first()
        {
            return stated(self.index.returns.get(&target)?);
        }
        let bound = self.index.binding(
            self.file,
            reference.scope,
            name,
            reference.line,
            reference.byte,
        )?;
        let written = bound.type_name.as_str();
        let written = written
            .strip_prefix(facts::FULL_TYPE_PREFIX)
            .unwrap_or(written);
        if let Some(bounds) = stated(written) {
            return Some(bounds);
        }
        let parameter = rust_text::pointee(written);
        let mut scope = reference.scope;
        while let Some(local) = scope {
            let known = self.index.rust_generic_bounds.get(&(self.file, local));
            let bounds: Vec<String> = known
                .into_iter()
                .flatten()
                .filter(|(of, _)| **of == *parameter)
                .map(|(_, bound)| bound.to_string())
                .collect();
            if !bounds.is_empty() {
                return Some(bounds);
            }
            let facts = self.index.facts(self.file)?;
            scope = facts.symbols.get(local as usize)?.parent;
        }
        None
    }

    /// The method of a class. Of several, as `AsRef<Row>` and `AsRef<Page>` of one type have, the
    /// one for the type arguments of the value, or all that differ by the build alone.
    fn found(&self, value: &str, class: u32, name: &str) -> Option<Outcome> {
        if self.index.symbols[class as usize].kind == SymKind::Trait {
            let around = self.around.get();
            let base = self.index.base[self.file as usize];
            let test = self.index.input.files[self.file as usize].role == Role::Test
                || around.is_some_and(|scope| self.index.is_test(base + scope));
            let mut traits = vec![class];
            let others = split(value).1.into_iter();
            traits.extend(others.filter_map(|one| class_of(one.strip_prefix(ALSO)?)));
            return self.index.rust_dispatched(&traits, name, test);
        }
        let methods = self.index.members(class, name);
        if methods.len() > 1 {
            // `impl Call<Head>` and `impl Call<Body>` can have methods with equal headers.
            let chosen = self.applied(value, &methods);
            if let Some(method) = chosen {
                return Some(super::pick(&[method], Confidence::Inferred));
            }
            let header = |method: &u32| self.index.header(*method);
            let same = methods
                .iter()
                .all(|other| header(other) == header(&methods[0]));
            if !same {
                return None;
            }
        }
        self.index.chain_targets(&[class], name)
    }

    /// The method of `impl Shape for Vec<Row>` for a list of rows.
    fn implemented(&self, value: &str, name: &str) -> Option<Outcome> {
        let (head, argument) = match item_of(value).filter(|_| value.starts_with('[')) {
            Some(item) => ("Vec", item),
            None => {
                let (head, arguments) = split(value);
                (head, (*arguments.first()?).to_owned())
            }
        };
        let argument = self.index.symbols[class_of(&argument)? as usize].name;
        let mut methods = self.index.by_name.get(name)?.clone();
        methods.retain(|&mut method| {
            self.index.symbols[method as usize].kind.is_callable()
                && self.index.rust_owner(method) == Some(head)
        });
        let method = self
            .index
            .rust_applied_member(&methods, argument.as_str())?;
        Some(super::pick(&[method], Confidence::Inferred))
    }

    fn is_local(&self, name: &str, reference: &Ref) -> bool {
        let (scope, line, byte) = (reference.scope, reference.line, reference.byte);
        self.line_of(name, byte).is_some()
            || self
                .index
                .binding(self.file, scope, name, line, byte)
                .is_some()
    }

    /// Whether a name in front of a call is a newer one than the reader bound.
    pub(super) fn is_newer(&self, reference: &Ref) -> bool {
        let Some(name) = reference.qualifier.as_deref() else {
            return false;
        };
        let Some(line) = self.line_of(name, reference.byte) else {
            return false;
        };
        let bound = self.index.binding(
            self.file,
            reference.scope,
            name,
            reference.line,
            reference.byte,
        );
        bound.is_none_or(|binding| {
            binding.type_name.is_empty()
                || binding.value_byte == facts::NO_BYTE
                || binding.value_byte + 8 < self.lines[line as usize].at
        })
    }

    fn receiver(&self, reference: &Ref) -> Option<String> {
        let qualifier = reference.qualifier.as_deref()?;
        let site = Site {
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
            names: None,
        };
        let Some(chain) = qualifier.strip_prefix(facts::CHAIN_QUALIFIER_PREFIX) else {
            return self.value(qualifier, site);
        };
        let Some(link) = chain.strip_prefix('@') else {
            return self.chained(None, chain.split(','), site);
        };
        // `@byte:tries(callback),field`: the call before this one.
        let (link, fields) = link.split_once(',').unwrap_or((link, ""));
        let (byte, tries) = link.split_once(':')?;
        let byte: u32 = byte.parse().ok()?;
        let (tries, callback) = tries.split_once('(').unwrap_or((tries, ""));
        let tries: usize = tries.parse().ok()?;
        let mut value = self.call_before(byte, callback.strip_suffix(')').unwrap_or(callback))?;
        for _ in 0..tries {
            value = self.unwrapped(&value)?;
        }
        if fields.is_empty() {
            return Some(value);
        }
        self.chained(Some(value), fields.split(','), site)
    }

    /// The value of the call at `byte`, whose arguments are `given`.
    fn call_before(&self, byte: u32, given: &str) -> Option<String> {
        if let Some(value) = self.called.borrow().get(&byte) {
            return value.clone();
        }
        let _deeper = self.enter()?;
        let calls = self.calls.get_or_init(|| {
            let calls = self.references.iter().enumerate();
            calls
                .filter(|(_, reference)| reference.kind == RefKind::Call)
                .map(|(index, reference)| (reference.byte, index as u32))
                .collect()
        });
        let value = (|| {
            let reference = &self.references[*calls.get(&byte)? as usize];
            let receiver = self.receiver(reference);
            let site = Site {
                scope: reference.scope,
                line: reference.line,
                byte,
                names: None,
            };
            let call = match given.strip_prefix("::<") {
                Some(_) => format!(".{}{given}()", reference.name),
                None => format!(".{}({given})", reference.name),
            };
            let on_self = reference.qualifier.as_deref() == Some("self");
            self.behind_value(&mut Text::new(&call), receiver, site, on_self)
        })();
        if !self.limited.get() {
            self.called.borrow_mut().insert(byte, value.clone());
        }
        value
    }

    /// The value of the steps of a chain: `self`, `rows`, `iter()`, `map()`, `#arg0`.
    fn chained<'t>(
        &self,
        start: Option<String>,
        steps: impl Iterator<Item = &'t str>,
        site: Site<'_>,
    ) -> Option<String> {
        let steps: Vec<&str> = steps.collect();
        let mut value = start;
        let mut at = 0;
        while let Some(step) = steps.get(at) {
            let taken = steps
                .get(at + 1)
                .and_then(|next| next.strip_prefix(facts::STEP_CLOSURE_PARAMETER));
            if let Some(place) = taken {
                let (argument, place) = place.split_once(':').unwrap_or(("0", place));
                let before = "?,".repeat(argument.parse::<usize>().ok().filter(|&at| at < 8)?);
                let name = step.split('(').next()?;
                let call = format!(".{name}({before}");
                *self.asked.borrow_mut() = None;
                self.behind_value(&mut Text::new(&call), value, site, false);
                let takes = self.asked.borrow_mut().take()?;
                value = known(takes.get(place.parse::<usize>().ok()?)?.clone());
                at += 2;
                continue;
            }
            value = if at == 0 && value.is_none() {
                self.value(step, site)
            } else {
                let on_self = at == 1 && steps[0] == "self";
                self.behind_value(&mut Text::new(&format!(".{step}")), value, site, on_self)
            };
            value.as_ref()?;
            at += 1;
        }
        value
    }

    /// One value deeper, as long as the guard is held.
    fn enter(&self) -> Option<Deeper<'_>> {
        self.steps.set(self.steps.get() + 1);
        if self.depth.get() >= DEEPEST || self.steps.get() > STEPS {
            self.limited.set(true);
            return None;
        }
        self.depth.set(self.depth.get() + 1);
        Some(Deeper(&self.depth))
    }

    fn value(&self, text: &str, site: Site<'_>) -> Option<String> {
        self.expression(&mut Text::new(text), site, true)
    }

    /// The value of the expression at the start of a text, which is read up to its end.
    fn expression(&self, text: &mut Text<'_>, site: Site<'_>, literals: bool) -> Option<String> {
        let _deeper = self.enter()?;
        let value = self.operators(text, site, literals);
        value.and_then(known)
    }

    fn operators(&self, text: &mut Text<'_>, site: Site<'_>, literals: bool) -> Option<String> {
        let mut left = self.prefixed(text, site, literals);
        loop {
            if text.eats("..") {
                text.eats("=");
                if !text.is_at_end_of_value() {
                    self.prefixed(text, site, literals);
                }
                left = Some(format!(
                    "Iterator<Item = {}>",
                    left.as_deref().unwrap_or("_")
                ));
            } else if text.eats_word("as") {
                let written = text.type_text();
                left = known(self.plain(written, self.here(site), 0));
            } else if ["==", "!=", "<=", ">=", "&&", "||"]
                .iter()
                .any(|sign| text.eats(sign))
            {
                self.prefixed(text, site, literals);
                left = Some("bool".to_owned());
            } else if let Some(sign) = text.operator() {
                let right = self.prefixed(text, site, literals);
                left = if matches!(sign, "<" | ">") {
                    Some("bool".to_owned())
                } else {
                    self.operated(sign, left, right, site)
                };
            } else {
                return left;
            }
        }
    }

    fn prefixed(&self, text: &mut Text<'_>, site: Site<'_>, literals: bool) -> Option<String> {
        let _deeper = self.enter()?;
        if text.eats("&") || text.eats("*") {
            text.eats_word("mut");
            self.prefixed(text, site, literals)
        } else if text.eats("-") {
            let value = self.prefixed(text, site, literals)?;
            self.unary("neg", value, site)
        } else if text.eats("!") {
            let value = self.prefixed(text, site, literals)?;
            self.unary("not", value, site)
        } else {
            let mut start = *text;
            let on_self = start.eats("self") && start.starts(".");
            let value = self.atom(text, site, literals);
            self.behind_value(text, value, site, on_self)
        }
    }

    fn unary(&self, method: &str, value: String, site: Site<'_>) -> Option<String> {
        if class_of(&value).is_none() {
            return Some(value);
        }
        self.member(&value, method, "", &[], site)
    }

    /// `row + other`: the result of the `add` that the project writes for it.
    fn operated(
        &self,
        sign: &str,
        left: Option<String>,
        right: Option<String>,
        site: Site<'_>,
    ) -> Option<String> {
        let method = crate::domain::rust_text::operator_method(sign)?;
        let left = left?;
        if class_of(&left).is_some() {
            return self.member(&left, method, "", &[], site);
        }
        let Some(right) = right.filter(|right| class_of(right).is_some()) else {
            return Some(left);
        };
        // `2 * row`: `impl Mul<Row> for u32`.
        let methods = self.index.by_name.get(method)?;
        methods.iter().take(LINES).find_map(|&method| {
            let place = self.written_in(method, None, &[]);
            let header = self.index.header(method);
            let (_, written) = *parameters(header).first()?;
            let owner = self.index.rust_owner(method)?;
            (class_of(&self.plain(owner, place, 0)).is_none()
                && self.plain(written, place, 0) == right)
                .then(|| {
                    self.plain(self.index.returns.get(&method)?, place, 0)
                        .into()
                })
                .flatten()
        })
    }

    /// The members, calls, indexes and marks behind a value.
    fn behind_value(
        &self,
        text: &mut Text<'_>,
        mut value: Option<String>,
        site: Site<'_>,
        mut on_self: bool,
    ) -> Option<String> {
        loop {
            let first_on_self = std::mem::take(&mut on_self);
            if text.eats("?") {
                value = value.and_then(|value| self.unwrapped(&value));
            } else if text.starts("[") {
                let index = text.group();
                value = value.and_then(|value| {
                    if rust_text::is_range(index) {
                        Some(value)
                    } else {
                        self.indexed(&value, site)
                    }
                });
            } else if text.starts("(") {
                self.arguments(text, site);
                value = value.and_then(|value| {
                    let (_, gives) = rust_text::function(&value)?;
                    known(gives.to_owned())
                });
            } else if !text.starts("..") && text.eats(".") {
                let name = text.step();
                if name.is_empty() {
                    return None;
                }
                if name == "await" {
                    continue;
                }
                if name.starts_with('#') {
                    value = value.and_then(|value| self.stepped(&value, name));
                    continue;
                }
                let named = text.turbofish();
                if !text.starts("(") {
                    value = value.and_then(|value| self.field(&value, name));
                    continue;
                }
                let arguments = self.arguments(text, site);
                if arguments.open {
                    if let Some(value) = &value {
                        let takes = self.takes(value, name, &arguments.given, site);
                        *self.asked.borrow_mut() = takes;
                    }
                    return None;
                }
                value = value.and_then(|value| {
                    self.member(&value, name, named, &arguments.given, site)
                        .or_else(|| {
                            // A bound describes the receiver but omits methods of this impl.
                            let scope = site.scope.filter(|_| first_on_self)?;
                            let method =
                                self.beside(name, self.index.base[self.file as usize] + scope)?;
                            let count = self.index.rust_parameter_count(method)?;
                            if count != (arguments.given.len(), true) {
                                return None;
                            }
                            self.result(method, Some(&value), named, &arguments.given, site)
                        })
                });
            } else {
                return value.and_then(known);
            }
        }
    }

    /// The steps of the readers: `#some`, `#item`, `#part1`.
    fn stepped(&self, value: &str, step: &str) -> Option<String> {
        if step == facts::STEP_INNER {
            return self.unwrapped(value);
        }
        if step == facts::STEP_ITEM {
            return self.item(value);
        }
        self.part(
            value,
            step.strip_prefix(facts::STEP_TUPLE_PART)?.parse().ok()?,
        )
    }

    fn part(&self, value: &str, place: usize) -> Option<String> {
        let inner = value.strip_prefix('(')?.strip_suffix(')')?;
        known((*list(inner).get(place)?).to_owned())
    }

    /// `Row` of `Option<Row>`, what `?` and `Some(row)` take out.
    fn unwrapped(&self, value: &str) -> Option<String> {
        let (head, arguments) = split(value);
        matches!(
            head,
            "Option" | "Result" | "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard"
        )
        .then(|| known((*arguments.first()?).to_owned()))
        .flatten()
    }

    fn item(&self, value: &str) -> Option<String> {
        self.behind(value.to_owned()).into_iter().find_map(|value| {
            if class_of(&value).is_some() {
                return known(self.associated(&value, "Item"));
            }
            known(super::rust_values::item(&value)?)
        })
    }

    fn indexed(&self, value: &str, site: Site<'_>) -> Option<String> {
        self.behind(value.to_owned()).into_iter().find_map(|value| {
            if class_of(&value).is_some() {
                return self.method(&value, "index", "", &[], site)?;
            }
            if let ("HashMap" | "BTreeMap" | "FxHashMap" | "IndexMap", arguments) = split(&value) {
                return known((*arguments.get(1)?).to_owned());
            }
            value
                .starts_with('[')
                .then(|| item_of(&value))
                .flatten()
                .and_then(known)
        })
    }

    /// A value and what it stands for: `*guard` for a guard, the `Target` of a `Deref`.
    fn behind(&self, value: String) -> Vec<String> {
        let mut found = vec![value];
        while found.len() < 5 {
            let last = &found[found.len() - 1];
            let next = if class_of(last).is_some() {
                self.associated(last, "Target")
            } else {
                match split(last) {
                    (
                        "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard" | "Ref" | "RefMut"
                        | "Reverse" | "Lazy" | "AssertUnwindSafe",
                        arguments,
                    ) => arguments.first().map_or("_", |one| one).to_owned(),
                    _ => break,
                }
            };
            if next == "_" || found.contains(&next) {
                break;
            }
            found.push(next);
        }
        found
    }

    /// `type Item = Row` of the type of a value, `Row` of a bound `Source<Item = Row>`.
    fn associated(&self, value: &str, name: &str) -> String {
        let (_, arguments) = split(value);
        let stated = arguments.iter().find_map(|argument| {
            let (stated, value) = argument.split_once('=')?;
            (stated.trim() == name).then(|| value.trim().to_owned())
        });
        if let Some(stated) = stated {
            return stated;
        }
        let Some(class) = class_of(value) else {
            return "_".to_owned();
        };
        let types: Ids = smallvec::smallvec![class];
        let Some((declared, file, scope)) = self.index.rust_agreed_type(&types, name) else {
            return self.bound_of_associated(class, name);
        };
        let Some(_deeper) = self.enter() else {
            return "_".to_owned();
        };
        let variables = self.variables(value, None);
        let place = Written {
            file,
            scope,
            this: Some(value),
            variables: &variables,
        };
        self.plain(declared, place, 0)
    }

    /// The trait of `type Item: Shape;`, or of `where T::Item: Shape` of the function around.
    fn bound_of_associated(&self, class: u32, name: &str) -> String {
        let unknown = || "_".to_owned();
        if self.index.symbols[class as usize].kind != SymKind::Trait {
            return unknown();
        }
        let Some(_deeper) = self.enter() else {
            return unknown();
        };
        let mut scope = self.around.get();
        while let Some(local) = scope {
            let symbol = self.index.base[self.file as usize] + local;
            if let Some(bound) = rust_text::associated_bound(self.index.header(symbol), name) {
                let place = self.written_in(symbol, None, &[]);
                return self.plain(bound, place, 0);
            }
            let facts = self.index.facts(self.file);
            scope = facts.and_then(|facts| facts.symbols.get(local as usize)?.parent);
        }
        let stated = self
            .index
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .find(|&&alias| {
                let record = &self.index.symbols[alias as usize];
                record.kind == SymKind::Alias && record.parent == class
            });
        let Some(&stated) = stated else {
            return unknown();
        };
        let signature = self.index.symbols[stated as usize].signature.as_str();
        match signature.trim_end_matches([';', ' ']).split_once(':') {
            Some((_, bound)) => {
                // The bound of `type Rows: Rows;` is the trait beside the one around.
                let place = Written {
                    scope: None,
                    ..self.written_in(class, None, &[])
                };
                self.plain(bound.trim(), place, 0)
            }
            None => unknown(),
        }
    }

    /// What the type parameters of the type of a value stand for, under the names that `method`
    /// of an `impl` has for them.
    fn variables(&self, value: &str, method: Option<u32>) -> Vec<(String, String)> {
        let Some(class) = class_of(value) else {
            return Vec::new();
        };
        let names = generics(self.index.header(class));
        let (_, arguments) = split(value);
        let own = method.and_then(|method| {
            let record = &self.index.symbols[method as usize];
            let local = method - self.index.base[record.file as usize];
            self.index
                .rust_generic_parameters
                .get(&(record.file, local))
        });
        let renamed = own.filter(|own| {
            !names
                .iter()
                .all(|name| own.iter().any(|known| **known == **name))
        });
        names
            .iter()
            .enumerate()
            .filter_map(|(place, name)| {
                let name = match renamed {
                    Some(own) => own.get(place).map_or(*name, |known| known),
                    None => name,
                };
                let value = arguments.get(place).copied().unwrap_or("_");
                (value != "_").then(|| (name.to_owned(), value.to_owned()))
            })
            .collect()
    }

    fn field(&self, value: &str, name: &str) -> Option<String> {
        self.behind(value.to_owned()).into_iter().find_map(|value| {
            if let Some(class) = class_of(&value) {
                let written = self.index.written_field(class, name).or_else(|| {
                    let key = &(class, name);
                    self.index.field_types.get(key).copied()
                })?;
                return known(self.held(class, &value, written));
            }
            self.part(&value, name.parse().ok()?)
        })
    }

    /// A type that is written in the declaration of `class`, for one of its values.
    fn held(&self, class: u32, value: &str, written: &str) -> String {
        let variables = self.variables(value, None);
        self.plain(written, self.written_in(class, Some(value), &variables), 0)
    }

    fn written_in<'e>(
        &self,
        symbol: u32,
        this: Option<&'e str>,
        variables: &'e [(String, String)],
    ) -> Written<'e> {
        let file = self.index.symbols[symbol as usize].file;
        Written {
            file,
            scope: Some(symbol - self.index.base[file as usize]),
            this,
            variables,
        }
    }

    fn here(&self, site: Site<'_>) -> Written<'static> {
        Written {
            file: self.file,
            scope: site.scope,
            this: None,
            variables: &[],
        }
    }

    /// What a call of a member gives.
    fn member(
        &self,
        value: &str,
        name: &str,
        named: &str,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<String> {
        let _deeper = self.enter()?;
        let found = self.member_of(value, name, named, given, site);
        found.and_then(known)
    }

    fn member_of(
        &self,
        value: &str,
        name: &str,
        named: &str,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<String> {
        for value in self.behind(value.to_owned()) {
            if class_of(&value).is_none() {
                if let Some(found) = self.platform(&value, name, named, given, site) {
                    return Some(found);
                }
                continue;
            }
            if let Some(found) = self.method(&value, name, named, given, site) {
                return found;
            }
            if keeps_type(name) {
                return Some(value);
            }
            // The adapters of the standard library on an iterator of the project.
            let item = self.associated(&value, "Item");
            if item != "_" {
                let items = format!("Iterator<Item = {item}>");
                if let Some(found) = self.platform(&items, name, named, given, site) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// The one of several methods that stands in the `impl` for the first argument of a type.
    fn applied(&self, value: &str, methods: &[u32]) -> Option<u32> {
        let (_, arguments) = split(value);
        let one = arguments.first()?;
        let argument = match class_of(one) {
            Some(class) => self.index.symbols[class as usize].name.as_str(),
            None => one.strip_prefix(UNDECLARED)?,
        };
        self.index.rust_applied_member(methods, argument)
    }

    /// The method `name` of the type of a value.
    fn method_named(&self, value: &str, name: &str) -> Option<u32> {
        let class = class_of(value)?;
        let mut methods = self.index.members(class, name);
        methods.retain(|&mut method| self.index.symbols[method as usize].kind.is_callable());
        match methods.as_slice() {
            [] => None,
            &[method] => Some(method),
            several => {
                let chosen = self.applied(value, several);
                let result = |method: &u32| self.index.returns.get(method);
                let same = several
                    .iter()
                    .all(|other| result(other) == result(&several[0]));
                chosen.or(same.then_some(several[0]))
            }
        }
    }

    /// The result of a method of the project; `None` for a type without such a one.
    #[expect(clippy::option_option, reason = "no method and no known result differ")]
    fn method(
        &self,
        value: &str,
        name: &str,
        named: &str,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<Option<String>> {
        let method = self.method_named(value, name)?;
        Some(self.result(method, Some(value), named, given, site))
    }

    /// What the function `target` gives for these arguments.
    fn result(
        &self,
        target: u32,
        this: Option<&str>,
        named: &str,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<String> {
        let result = *self.index.returns.get(&target)?;
        // `Call::new()` runs a function of `impl Call<Head>`.
        let stated = this
            .filter(|this| split(this).1.first() == Some(&"_"))
            .and_then(class_of)
            .and_then(|class| self.in_own_impl(class, self.written_in(target, None, &[])));
        let this = stated.as_deref().or(this);
        let mut variables = this
            .map(|this| self.variables(this, Some(target)))
            .unwrap_or_default();
        self.unify(target, this, named, given, &mut variables, site);
        known(self.plain(result, self.written_in(target, this, &variables), 0))
    }

    /// Adds what the arguments say about the type parameters of the function `target`.
    fn unify(
        &self,
        target: u32,
        this: Option<&str>,
        named: &str,
        given: &[Argument<'_>],
        variables: &mut Vec<(String, String)>,
        site: Site<'_>,
    ) {
        let header = self.index.header(target);
        let own = generics(header);
        let types = named
            .strip_prefix("::<")
            .and_then(|rest| rest.strip_suffix('>'));
        for (name, written) in own.iter().zip(types.map(list).unwrap_or_default()) {
            let value = self.plain(written, self.here(site), 0);
            if value != "_" {
                variables.push(((*name).to_owned(), value));
            }
        }
        let open: Vec<(String, String)> = own
            .iter()
            .map(|name| ((*name).to_owned(), format!("${name}")))
            .chain(this.and_then(class_of).into_iter().flat_map(|class| {
                generics(self.index.header(class))
                    .into_iter()
                    .map(|name| (name.to_owned(), format!("${name}")))
            }))
            .filter(|(name, _)| !variables.iter().any(|(known, _)| known == name))
            .collect();
        if open.is_empty() {
            return;
        }
        let parameters = parameters(header);
        for (argument, (_, written)) in given.iter().zip(&parameters) {
            if let Some(value) = &argument.value {
                let names: Vec<_> = variables.iter().chain(&open).cloned().collect();
                let pattern = self.function_type(target, written, this, &names);
                matched(&pattern, value, variables);
            }
        }
        // A closure gives what it does for what the other arguments say.
        for (argument, (_, written)) in given.iter().zip(&parameters) {
            let Some(closure) = argument.closure else {
                continue;
            };
            let names: Vec<_> = variables.iter().chain(&open).cloned().collect();
            let pattern = self.function_type(target, written, this, &names);
            if let Some((takes, gives)) = rust_text::function(&pattern)
                && gives.contains('$')
            {
                let takes: Vec<String> = takes
                    .iter()
                    .map(|take| if take.contains('$') { "_" } else { take }.to_owned())
                    .collect();
                if let Some(value) = self.closure_gives(closure, &takes, site) {
                    matched(gives, &value, variables);
                }
            }
        }
    }

    /// The type of a parameter; for `run: F` the function type that bounds `F`.
    fn function_type(
        &self,
        target: u32,
        written: &str,
        this: Option<&str>,
        variables: &[(String, String)],
    ) -> String {
        let bound = bound_of(self.index.header(target), rust_text::pointee(written))
            .filter(|bound| rust_text::is_function(bound));
        let place = self.written_in(target, this, variables);
        self.plain(bound.unwrap_or(written), place, 0)
    }

    /// What the body of a closure gives when it takes these values.
    fn closure_gives(
        &self,
        (parameters, body): (&str, &str),
        takes: &[String],
        site: Site<'_>,
    ) -> Option<String> {
        self.with_names(parameters, takes, site, |site| self.value(body, site))
    }

    /// Reads something where the names of closure parameters are known.
    fn with_names<T>(
        &self,
        parameters: &str,
        takes: &[String],
        site: Site<'_>,
        read: impl FnOnce(Site<'_>) -> Option<T>,
    ) -> Option<T> {
        let mut named: Vec<(&str, Option<String>)> = Vec::new();
        for (place, pattern) in list(parameters).into_iter().enumerate() {
            let value = takes.get(place).filter(|value| *value != "_");
            for name in rust_text::names(pattern) {
                named.push((
                    name,
                    self.taken(pattern, value.map(String::as_str), name, site),
                ));
            }
        }
        self.with_all(&named, site, read)
    }

    fn with_all<T>(
        &self,
        names: &[(&str, Option<String>)],
        site: Site<'_>,
        read: impl FnOnce(Site<'_>) -> Option<T>,
    ) -> Option<T> {
        let names = Named {
            names,
            outer: site.names,
        };
        read(Site {
            names: Some(&names),
            ..site
        })
    }

    /// What a closure takes as an argument of a member call.
    fn takes(
        &self,
        value: &str,
        name: &str,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<Vec<String>> {
        self.behind(value.to_owned()).into_iter().find_map(|value| {
            if class_of(&value).is_some() {
                if let Some(method) = self.method_named(&value, name) {
                    return self.function_takes(method, Some(&value), given, site);
                }
                let item = self.associated(&value, "Item");
                return (item != "_")
                    .then(|| self.platform_takes(&format!("Iterator<Item = {item}>"), name, given))
                    .flatten();
            }
            self.platform_takes(&value, name, given)
        })
    }

    fn function_takes(
        &self,
        target: u32,
        this: Option<&str>,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<Vec<String>> {
        let mut variables = this
            .map(|this| self.variables(this, Some(target)))
            .unwrap_or_default();
        self.unify(target, this, "", given, &mut variables, site);
        let (_, written) = *parameters(self.index.header(target)).get(given.len())?;
        let written = self.function_type(target, written, this, &variables);
        let (takes, _) = rust_text::function(&written)?;
        Some(takes.into_iter().map(str::to_owned).collect())
    }

    fn platform_takes(
        &self,
        value: &str,
        name: &str,
        given: &[Argument<'_>],
    ) -> Option<Vec<String>> {
        let (head, arguments) = split(value);
        let first = arguments.first().map(|one| (*one).to_owned());
        match (head, name) {
            ("Entry", "and_modify") => return Some(vec![(*arguments.get(1)?).to_owned()]),
            (head, "with") if is_cell(head) => return Some(vec![value.to_owned()]),
            (head, "with_borrow" | "with_borrow_mut") if is_cell(head) => {
                return Some(vec![first?]);
            }
            _ => {}
        }
        let (kind, parts) = container(value)?;
        if matches!(name, "fold" | "try_fold") && given.len() == 1 {
            let start = given[0].value.clone().unwrap_or_else(|| "_".to_owned());
            return Some(vec![start, (*parts.first()?).to_owned()]);
        }
        let takes: Vec<String> = (0..3)
            .map_while(|place| closure_parameter(kind, &parts, name, given.len(), place))
            .collect();
        (!takes.is_empty()).then_some(takes)
    }

    /// What a function given as an argument gives for these values.
    fn gives(&self, argument: &Argument<'_>, takes: &[String], site: Site<'_>) -> Option<String> {
        match (argument.closure, &argument.value) {
            (Some(closure), _) => self.closure_gives(closure, takes, site),
            (None, Some(function)) => known(rust_text::function(function)?.1.to_owned()),
            _ => None,
        }
    }

    /// What a member of a standard type gives.
    fn platform(
        &self,
        value: &str,
        name: &str,
        named: &str,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<String> {
        let (head, arguments) = split(value);
        let first = arguments.first().map_or("_", |one| one);
        let second = arguments.get(1).map_or("_", |one| one);
        let types = named
            .strip_prefix("::<")
            .and_then(|rest| rest.strip_suffix('>'));
        let stated = || self.plain(types.unwrap_or("_"), self.here(site), 0);
        let last = || {
            let takes = self.platform_takes(value, name, &given[..given.len().checked_sub(1)?]);
            self.gives(given.last()?, &takes.unwrap_or_default(), site)
        };
        let gives = || last().unwrap_or_else(|| "_".to_owned());
        if is_cell(head) {
            return match name {
                "borrow" | "borrow_mut" | "get_mut" | "into_inner" | "load" | "load_full"
                | "take" | "replace" => Some(first.to_owned()),
                "get" if head == "Cell" => Some(first.to_owned()),
                "get" => Some(format!("Option<{first}>")),
                "get_or_init" => Some(first.to_owned()),
                "try_borrow" | "try_borrow_mut" => Some(format!("Result<{first},_>")),
                "with" | "with_borrow" | "with_borrow_mut" => last(),
                _ if keeps_type(name) => Some(value.to_owned()),
                _ => None,
            };
        }
        let iterator = |item: &str| Some(format!("Iterator<Item = {item}>"));
        match (head, name) {
            ("AtomicPtr", "load" | "swap" | "into_inner") => return known(first.to_owned()),
            ("str" | "String", "as_bytes" | "into_bytes" | "as_bytes_mut" | "to_vec") => {
                return Some("[u8]".to_owned());
            }
            ("str" | "String", "chars") => return iterator("char"),
            ("str" | "String", "bytes") => return iterator("u8"),
            ("bool", "then") => return Some(format!("Option<{}>", gives())),
            ("bool", "then_some") => {
                let value = given.first()?.value.as_deref().unwrap_or("_");
                return Some(format!("Option<{value}>"));
            }
            (_, "parse") => return Some(format!("Result<{},_>", stated())),
            (_, "to_string") => return Some("String".to_owned()),
            (_, "len" | "count") => return Some("usize".to_owned()),
            ("Option", "map") => return Some(format!("Option<{}>", gives())),
            ("Result", "map") => return Some(format!("Result<{},{second}>", gives())),
            ("Result", "map_err") => return Some(format!("Result<{first},{}>", gives())),
            ("Option" | "Result", "and_then" | "map_or" | "map_or_else") => {
                return last().or_else(|| given.first()?.value.clone());
            }
            ("Option", "or_else") => return Some(value.to_owned()),
            ("Option", "ok_or") => {
                let error = given.first()?.value.as_deref().unwrap_or("_");
                return Some(format!("Result<{first},{error}>"));
            }
            ("Option", "ok_or_else") => return Some(format!("Result<{first},{}>", gives())),
            ("Option", "zip") => {
                let other = self.unwrapped(given.first()?.value.as_deref()?)?;
                return Some(format!("Option<({first},{other})>"));
            }
            ("HashMap" | "BTreeMap" | "FxHashMap" | "IndexMap", "entry") => {
                return Some(format!("Entry<{first},{second}>"));
            }
            (
                "Entry",
                "or_default" | "or_insert" | "or_insert_with" | "or_insert_with_key"
                | "or_insert_entry",
            ) => return Some(second.to_owned()),
            ("Entry", "and_modify") => return Some(value.to_owned()),
            _ => {}
        }
        if let Some((_, parts)) = container(value)
            && head == "Iterator"
        {
            let item = *parts.first()?;
            match name {
                "map" => return iterator(&gives()),
                "filter_map" | "flat_map" | "map_while" => {
                    let inner = last().and_then(|value| self.item(&value));
                    return iterator(inner.as_deref().unwrap_or("_"));
                }
                "find_map" => return last(),
                "fold" => return given.first()?.value.clone().or_else(last),
                "zip" => {
                    let other = given
                        .first()?
                        .value
                        .as_deref()
                        .and_then(|value| self.item(value));
                    return iterator(&format!("({item},{})", other.as_deref().unwrap_or("_")));
                }
                "flatten" => return iterator(&self.item(item)?),
                "collect" => return known(rust_text::collected(&stated(), item)),
                "partition" => return Some(format!("([{item}],[{item}])")),
                "unzip" => {
                    let (left, right) = (self.part(item, 0)?, self.part(item, 1)?);
                    return Some(format!("([{left}],[{right}])"));
                }
                "sum" | "product" => return known(stated()),
                _ => {}
            }
        }
        if let Some((kind, parts)) = container(value)
            && let Some(found) = method_result(kind, &parts, name)
        {
            return Some(found);
        }
        match name {
            "concat" if value.starts_with('[') => item_of(value),
            "iter" | "into_iter" if value.starts_with('[') => iterator(&item_of(value)?),
            _ if keeps_type(name) => Some(value.to_owned()),
            _ => None,
        }
    }

    /// The arguments of a call, whose open bracket comes next.
    fn arguments<'t>(&self, text: &mut Text<'t>, site: Site<'_>) -> Arguments<'t> {
        text.eats("(");
        let mut given = Vec::new();
        loop {
            if text.eats(")") {
                return Arguments { given, open: false };
            }
            if text.is_empty() {
                return Arguments { given, open: true };
            }
            if let Some(closure) = text.closure() {
                given.push(Argument {
                    value: None,
                    closure: Some(closure),
                });
            } else {
                let value = self.expression(text, site, true);
                given.push(Argument {
                    value,
                    closure: None,
                });
            }
            text.pass_value();
            if !text.eats(",") && !text.starts(")") && !text.is_empty() {
                text.skip_one();
            }
        }
    }

    fn atom(&self, text: &mut Text<'_>, site: Site<'_>, literals: bool) -> Option<String> {
        if text.starts("(") {
            let inner = text.group();
            let mut parts = Text::new(inner);
            let mut values = Vec::new();
            while !parts.is_empty() {
                values.push(self.expression(&mut parts, site, true));
                parts.pass_value();
                if !parts.eats(",") {
                    parts.skip_one();
                }
            }
            if values.len() == 1 && !inner.trim_end().ends_with(',') {
                return values.pop()?;
            }
            let values: Vec<String> = values
                .into_iter()
                .map(|value| value.unwrap_or_else(|| "_".to_owned()))
                .collect();
            return Some(format!("({})", values.join(",")));
        }
        if text.starts("[") {
            let inner = text.group();
            return Some(self.listed(inner, site));
        }
        if text.starts("{") {
            let inner = text.group();
            return self.block(inner, site);
        }
        if let Some((parameters, body)) = text.closure() {
            let takes: Vec<String> = list(parameters)
                .into_iter()
                .map(|pattern| {
                    let written =
                        rust_text::annotation(pattern).map_or("_", |(_, written)| written);
                    self.plain(written, self.here(site), 0)
                })
                .collect();
            let gives = self.closure_gives((parameters, body), &takes, site);
            return Some(format!(
                "Fn({})->{}",
                takes.join(","),
                gives.as_deref().unwrap_or("_")
            ));
        }
        if text.starts("<") {
            return self.qualified(text, site);
        }
        if let Some(literal) = text.literal() {
            return Some(literal.to_owned());
        }
        let word = text.peek_word();
        match word {
            "" => {
                return None;
            }
            "if" | "match" => return self.branches(text, site),
            "unsafe" | "async" | "const" => {
                text.eats_word(word);
                text.eats_word("move");
                return self.atom(text, site, literals);
            }
            "return" | "break" | "continue" | "loop" | "while" | "for" | "let" => {
                text.pass_value();
                return None;
            }
            _ => {}
        }
        let path = text.path();
        let named = text.turbofish();
        if text.starts("!") && !text.starts("!=") {
            text.eats("!");
            let inner = text.group();
            return match path_name(&path) {
                "vec" => Some(self.listed(inner, site)),
                "format" => Some("String".to_owned()),
                "dbg" => self.value(inner, site),
                // `ready!(self.poll(cx))` and `tri!(read())` give what is inside, as `?` does.
                "ready" | "tri" | "try" => {
                    let value = self.value(inner, site)?;
                    match split(&value) {
                        ("Poll", arguments) => known((*arguments.first()?).to_owned()),
                        _ => self.unwrapped(&value),
                    }
                }
                _ => None,
            };
        }
        if text.starts("(") {
            let arguments = self.arguments(text, site);
            return self.path_call(&path, named, arguments, site);
        }
        let typed = path_name(&path).starts_with(|ch: char| ch.is_ascii_uppercase());
        if literals && typed && text.starts("{") {
            let inner = text.group();
            return self.literal(&path, named, inner, site);
        }
        self.name(&path, site)
    }

    /// `[row, other]`, `vec![Row::default(); 3]`.
    fn listed(&self, inner: &str, site: Site<'_>) -> String {
        let mut text = Text::new(inner);
        let mut found: Option<String> = None;
        while found.is_none() && !text.is_empty() {
            found = self.expression(&mut text, site, true);
            text.pass_value();
            if !text.eats(",") {
                break;
            }
        }
        format!("[{}]", found.as_deref().unwrap_or("_"))
    }

    /// The last expression of a block, with the names that its `let`s introduce.
    fn block(&self, inner: &str, site: Site<'_>) -> Option<String> {
        let _deeper = self.enter()?;
        let mut text = Text::new(inner);
        self.statements(&mut text, site, 0)
    }

    fn statements(&self, text: &mut Text<'_>, site: Site<'_>, depth: usize) -> Option<String> {
        loop {
            if text.is_empty() || depth > 24 {
                return None;
            }
            if text.eats_word("let") {
                let pattern = text.until_assigned();
                let value = self.expression(text, site, true);
                text.pass_statement();
                text.eats(";");
                let mut named = Vec::new();
                for name in rust_text::names(pattern) {
                    named.push((name, self.taken(pattern, value.as_deref(), name, site)));
                }
                return self.with_all(&named, site, |site| self.statements(text, site, depth + 1));
            }
            let branches = matches!(
                text.peek_word(),
                "if" | "match" | "for" | "while" | "loop" | "unsafe"
            );
            let start = *text;
            let value = self.expression(text, site, true);
            if text.is_empty() {
                return value;
            }
            if text.eats(";") {
                continue;
            }
            if branches {
                // A statement that ends with its block needs no `;`.
                text.pass_blocks(start);
                if text.is_empty() {
                    return value;
                }
                continue;
            }
            text.pass_statement();
            if !text.eats(";") {
                return value.filter(|_| text.is_empty());
            }
        }
    }

    /// The first branch of an `if` or `match` that tells its value.
    fn branches(&self, text: &mut Text<'_>, site: Site<'_>) -> Option<String> {
        let _deeper = self.enter()?;
        self.branches_of(text, site)
    }

    fn branches_of(&self, text: &mut Text<'_>, site: Site<'_>) -> Option<String> {
        let mut found = None;
        if text.eats_word("match") {
            let subject = self.expression(text, site, false);
            text.pass_to_block();
            let mut arms = Text::new(text.group());
            while !arms.is_empty() && found.is_none() {
                let pattern = arms.until_arrow();
                let pattern = pattern.split(" if ").next().unwrap_or(pattern);
                let mut value = None;
                self.with_pattern(pattern, subject.as_deref(), site, |site| {
                    value = self.expression(&mut arms, site, true);
                    None::<()>
                });
                found = value;
                arms.pass_value();
                arms.eats(",");
            }
            return found;
        }
        while text.eats_word("if") {
            let mut named: Vec<(&str, Option<String>)> = Vec::new();
            loop {
                if text.eats_word("let") {
                    let pattern = text.until_assigned();
                    let value = self.expression(text, site, false);
                    for name in rust_text::names(pattern) {
                        named.push((name, self.taken(pattern, value.as_deref(), name, site)));
                    }
                } else {
                    self.expression(text, site, false);
                }
                if !text.eats("&&") {
                    break;
                }
            }
            text.pass_to_block();
            let inner = text.group();
            if found.is_none() {
                found = self.with_all(&named, site, |site| self.block(inner, site));
            }
            if !text.eats_word("else") {
                break;
            }
            if text.starts("{") {
                let inner = text.group();
                if found.is_none() {
                    found = self.block(inner, site);
                }
                break;
            }
        }
        found
    }

    fn with_pattern<T>(
        &self,
        pattern: &str,
        value: Option<&str>,
        site: Site<'_>,
        read: impl FnOnce(Site<'_>) -> Option<T>,
    ) -> Option<T> {
        let named: Vec<(&str, Option<String>)> = rust_text::names(pattern)
            .into_iter()
            .map(|name| (name, self.taken(pattern, value, name, site)))
            .collect();
        self.with_all(&named, site, read)
    }

    /// `<Row as Default>::default()`.
    fn qualified(&self, text: &mut Text<'_>, site: Site<'_>) -> Option<String> {
        let inner = text.angles()?;
        let written = rust_text::cast(inner).map_or(inner, |(written, _)| written);
        let this = known(self.plain(written, self.here(site), 0));
        text.eats("::");
        let name = text.word();
        let named = text.turbofish();
        if !text.starts("(") {
            return None;
        }
        let arguments = self.arguments(text, site);
        self.associated_call(&this?, name, named, &arguments.given, site)
    }

    /// `Row::load(path)` on a type.
    fn associated_call(
        &self,
        this: &str,
        name: &str,
        named: &str,
        given: &[Argument<'_>],
        site: Site<'_>,
    ) -> Option<String> {
        if class_of(this).is_some()
            && let Some(found) = self.method(this, name, named, given, site)
        {
            return found;
        }
        match name {
            "default" | "from" | "new" | "with_capacity" | "from_iter" => Some(this.to_owned()),
            "try_from" | "from_str" => Some(format!("Result<{this},_>")),
            "clone" => given.first()?.value.clone(),
            _ => None,
        }
    }

    /// `Row { .. }`, `Self { .. }`, `Event::Row { .. }`.
    fn literal(&self, path: &str, named: &str, inner: &str, site: Site<'_>) -> Option<String> {
        if let Some((_, owner)) = self.variant(path, site) {
            return Some(self.open_class(owner));
        }
        let written = format!("{path}{}", named.strip_prefix("::").unwrap_or(named));
        let value = known(self.plain(&written, self.here(site), 0))?;
        let class = class_of(&value)?;
        if !value.contains('_') {
            return Some(value);
        }
        let mut variables = Vec::new();
        let open = self.open_variables(class);
        for field in list(inner).into_iter().take(16) {
            let (name, written) = field.split_once(':').unwrap_or((field, field));
            if let Some(value) = self.value(written, site)
                && let Some(declared) = self
                    .index
                    .written_field(class, name.trim())
                    .or_else(|| self.index.field_types.get(&(class, name.trim())).copied())
            {
                let place = self.written_in(class, None, &open);
                matched(&self.plain(declared, place, 0), &value, &mut variables);
            }
        }
        Some(self.with_arguments(class, &variables))
    }

    /// The type parameters of a class as what is looked for.
    fn open_variables(&self, class: u32) -> Vec<(String, String)> {
        generics(self.index.header(class))
            .into_iter()
            .map(|name| (name.to_owned(), format!("${name}")))
            .collect()
    }

    fn with_arguments(&self, class: u32, variables: &[(String, String)]) -> String {
        let names = generics(self.index.header(class));
        if names.is_empty() {
            return format!("#{class}");
        }
        let arguments: Vec<&str> = names
            .iter()
            .map(|name| {
                let found = variables.iter().find(|(known, _)| known == name);
                found.map_or("_", |(_, value)| value.as_str())
            })
            .collect();
        format!("#{class}<{}>", arguments.join(","))
    }

    fn open_class(&self, class: u32) -> String {
        self.with_arguments(class, &[])
    }

    /// The variant that a path names, and its enum.
    fn variant(&self, path: &str, site: Site<'_>) -> Option<(u32, u32)> {
        let found = match split_path(path) {
            Some(("Self", name)) => {
                let owners = self.index.owner_type(self.file, site.scope)?;
                let members = owners
                    .iter()
                    .flat_map(|&owner| self.index.members(owner, name));
                members.collect::<Ids>()
            }
            Some((qualifier, name)) => self.index.qualified_symbols(
                self.file,
                Some(self.imports),
                site.scope,
                qualifier,
                name,
            )?,
            None => {
                let opened = self
                    .index
                    .rust_glob_variant(self.file, self.imports, path, site.line);
                match (opened, self.imports.names.get(path)) {
                    (Some(variant), _) => smallvec::smallvec![variant],
                    (None, Some(super::Target::Symbols(symbols))) => {
                        symbols.iter().copied().collect()
                    }
                    _ => return None,
                }
            }
        };
        found.iter().find_map(|&symbol| {
            let record = &self.index.symbols[symbol as usize];
            let owner = record.parent;
            (record.kind == SymKind::Const
                && owner != NONE
                && self.index.symbols[owner as usize].kind == SymKind::Enum)
                .then_some((symbol, owner))
        })
    }

    /// The value of a name or path that is not called.
    fn name(&self, path: &str, site: Site<'_>) -> Option<String> {
        if !path.contains("::") {
            if let Some(value) = self.local(path, site) {
                return value;
            }
            if path == "self" {
                return self.this(site);
            }
        }
        if let Some((_, owner)) = self.variant(path, site) {
            return Some(self.open_class(owner));
        }
        let scope = site.scope;
        let parts = split_path(path);
        let constant = match parts.is_some() {
            true => self
                .index
                .rust_path_value(self.file, self.imports, scope, path),
            false => self.index.rust_constant(self.file, self.imports, path),
        };
        if let Some(Ok(value)) = constant {
            return self.read(value);
        }
        if path == "None" {
            return Some("Option<_>".to_owned());
        }
        // `F::MASK` with `F: Float` and `const MASK: Self::Bits;`
        if let Some((parameter, name)) = parts
            && let Some(traits) = self.index.rust_owner_bound(self.file, scope, parameter)
        {
            return traits.iter().find_map(|&class| {
                let constants = self.index.by_name.get(name)?.iter().copied();
                let mut own =
                    constants.filter(|&id| self.index.symbols[id as usize].parent == class);
                let (_, written) = self.index.header(own.next()?).split_once(':')?;
                let written = written.split(['=', ';']).next()?.trim();
                let this = self.open_class(class);
                known(self.plain(written, self.written_in(class, Some(&this), &[]), 0))
            });
        }
        // In Table::<()>::new() the receiver names Table without calling it.
        if let Outcome::Targets(targets, _) = self.resolve(path, site, RefKind::Value)
            && let Some(&(target, _)) = targets.first()
        {
            let record = &self.index.symbols[target as usize];
            if record.kind.is_type() {
                return Some(self.open_class(target));
            }
            if record.kind.is_callable() {
                let result = self.index.returns.get(&target)?;
                let this = self.type_of_path(path, site);
                let this = this.or_else(|| {
                    let owner = self.index.rust_owner_of(target)?;
                    Some(self.open_class(*owner.first()?))
                });
                let place = self.written_in(target, this.as_deref(), &[]);
                return Some(format!("Fn()->{}", self.plain(result, place, 0)));
            }
        }
        None
    }

    /// The type of `self` in `impl Call<Head>`, which states the argument.
    fn in_own_impl(&self, owner: u32, place: Written<'_>) -> Option<String> {
        let method = place.scope? + self.index.base[place.file as usize];
        let argument = self.index.rust_impl_argument(method)?;
        let first = generics(self.index.header(owner)).first().copied()?;
        let value = self.argument(argument, place, 0);
        let states = match class_of(&value) {
            Some(class) => self.index.symbols[class as usize].kind != SymKind::Trait,
            None => value.starts_with(UNDECLARED),
        };
        states.then(|| self.with_arguments(owner, &[(first.to_owned(), value)]))
    }

    fn this(&self, site: Site<'_>) -> Option<String> {
        let Some(owners) = self.index.owner_type(self.file, site.scope) else {
            // `impl Size for [u8]`
            let method = site.scope? + self.index.base[self.file as usize];
            let owner = self
                .index
                .rust_owner(method)
                .filter(|owner| !owner.is_empty())?;
            return known(owner.to_owned());
        };
        let &[owner] = owners.as_slice() else {
            return None;
        };
        // Inside of its own `impl` the parameters of a type are what bounds them.
        let method = site.scope? + self.index.base[self.file as usize];
        let names = self
            .index
            .rust_generic_parameters
            .get(&(self.file, site.scope?));
        let own = generics(self.index.header(owner));
        if let Some(stated) = self.in_own_impl(owner, self.here(site)) {
            return Some(stated);
        }
        let bounded: Vec<(String, String)> = own
            .iter()
            .enumerate()
            .filter_map(|(place, name)| {
                let names = names?;
                // The parameters of the block come before those of the method.
                let here = match names.iter().any(|known| **known == **name) {
                    true => name,
                    false => names.get(place)?.as_ref(),
                };
                let imports = self.imports;
                let traits = self.index.rust_generic_bound_types(
                    self.file,
                    imports,
                    Some(method - self.index.base[self.file as usize]),
                    here,
                )?;
                (!traits.is_empty()).then(|| ((*name).to_owned(), self.of_bounds(&traits)))
            })
            .collect();
        Some(self.with_arguments(owner, &bounded))
    }

    /// The type in front of the last `::` of a path.
    fn type_of_path(&self, path: &str, site: Site<'_>) -> Option<String> {
        let (qualifier, _) = split_path(path)?;
        if qualifier == "Self" {
            return self.this(site);
        }
        known(self.plain(qualifier, self.here(site), 0))
    }

    fn resolve(&self, path: &str, site: Site<'_>, kind: RefKind) -> Outcome {
        let reference = Ref {
            kind,
            ..receiver_call(path, site.scope, site.line, site.byte)
        };
        self.index.resolve_ref(self.file, self.imports, &reference)
    }

    /// A value of the other reader of Rust values.
    fn read(&self, value: RustValue) -> Option<String> {
        match value {
            RustValue::Project(types) | RustValue::Applied { types, .. } => {
                match types.as_slice() {
                    &[class] => Some(self.open_class(class)),
                    _ => None,
                }
            }
            RustValue::Written {
                text,
                file,
                scope,
                this,
            } => {
                let this = this.and_then(|types| Some(self.open_class(*types.first()?)));
                let place = Written {
                    file,
                    scope,
                    this: this.as_deref(),
                    variables: &[],
                };
                known(self.plain(&text, place, 0))
            }
            RustValue::Standard | RustValue::Foreign { .. } => None,
        }
    }

    fn path_call(
        &self,
        path: &str,
        named: &str,
        arguments: Arguments<'_>,
        site: Site<'_>,
    ) -> Option<String> {
        let given = &arguments.given;
        let first = || given.first().and_then(|one| one.value.clone());
        if !path.contains("::")
            && let Some(value) = self.local(path, site)
        {
            let (takes, gives) = rust_text::function(value.as_deref()?)
                .map(|(takes, gives)| (takes.join(","), gives.to_owned()))?;
            if arguments.open {
                let taken = *list(&takes).get(given.len())?;
                let (takes, _) = rust_text::function(taken)?;
                *self.asked.borrow_mut() = Some(takes.into_iter().map(str::to_owned).collect());
                return None;
            }
            return known(gives);
        }
        let mut segments = path.rsplit("::");
        let (last, before) = (segments.next()?, segments.next().unwrap_or(""));
        let one = || first().unwrap_or_else(|| "_".to_owned());
        if !arguments.open {
            match (before, last) {
                ("", "Some") => return Some(format!("Option<{}>", one())),
                ("", "Ok") => return Some(format!("Result<{},_>", one())),
                ("", "Err") => return Some(format!("Result<_,{}>", one())),
                ("Box" | "Rc" | "Arc" | "Pin", "new" | "pin" | "clone" | "from")
                | ("mem", "take" | "replace")
                | ("Rc" | "Arc", "unwrap_or_clone" | "make_mut")
                | ("hint", "black_box") => return first(),
                ("Rc" | "Arc", "try_unwrap") => return Some(format!("Result<{},_>", one())),
                ("Rc" | "Arc", "downgrade") => return Some(format!("Weak<{}>", one())),
                (
                    cell @ ("RefCell" | "Cell" | "Mutex" | "RwLock" | "Reverse" | "OnceCell"
                    | "OnceLock"),
                    "new" | "from",
                ) => return Some(format!("{cell}<{}>", one())),
                ("iter", "once" | "repeat") => {
                    return Some(format!("Iterator<Item = {}>", one()));
                }
                ("thread" | "task" | "tokio", "spawn") => {
                    let gives = self.gives(given.first()?, &[], site);
                    return Some(format!("JoinHandle<{}>", gives.as_deref().unwrap_or("_")));
                }
                _ => {}
            }
        }
        if let Some((symbol, owner)) = self.variant(path, site) {
            let open = self.open_variables(owner);
            let mut variables = Vec::new();
            for (written, argument) in self.variant_fields(symbol).iter().zip(given) {
                if let Some(value) = &argument.value {
                    let place = self.written_in(owner, None, &open);
                    matched(&self.plain(written, place, 0), value, &mut variables);
                }
            }
            return Some(self.with_arguments(owner, &variables));
        }
        if let Outcome::Targets(targets, _) = self.resolve(path, site, RefKind::Call)
            && let Some(&(target, _)) = targets.first()
        {
            let record = &self.index.symbols[target as usize];
            if record.kind.is_type() {
                let open = self.open_variables(target);
                let mut variables = Vec::new();
                for (place, argument) in given.iter().enumerate().take(8) {
                    if let Some(value) = &argument.value
                        && let Some(declared) = self
                            .index
                            .field_types
                            .get(&(target, place.to_string().as_str()))
                    {
                        let place = self.written_in(target, None, &open);
                        matched(&self.plain(declared, place, 0), value, &mut variables);
                    }
                }
                return Some(self.with_arguments(target, &variables));
            }
            let owner = self.index.rust_owner_of(target);
            let this = owner.and_then(|owner| {
                let written = self
                    .type_of_path(path, site)
                    .filter(|written| class_of(written) == owner.first().copied());
                written.or_else(|| Some(self.open_class(*owner.first()?)))
            });
            // `Row::open(&row)` hands the receiver over as the first argument.
            let takes_self = rust_text::takes_self(self.index.header(target));
            let rest = &given[usize::from(takes_self && !given.is_empty())..];
            let this = match (takes_self, first()) {
                (true, Some(value)) if class_of(&value).is_some() => Some(value),
                _ => this,
            };
            if arguments.open {
                *self.asked.borrow_mut() = self.function_takes(target, this.as_deref(), rest, site);
                return None;
            }
            return self.result(target, this.as_deref(), named, rest, site);
        }
        // `let (tx, rx) = mpsc::channel::<Row>();`
        if matches!(
            last,
            "bounded" | "channel" | "sync_channel" | "unbounded" | "unbounded_channel"
        ) {
            let types = named
                .strip_prefix("::<")
                .and_then(|it| it.strip_suffix('>'));
            let held = self.plain(types.unwrap_or("_"), self.here(site), 0);
            return Some(format!("(Sender<{held}>,Receiver<{held}>)"));
        }
        let this = self.type_of_path(path, site)?;
        if this == "Default" && last == "default" {
            return None;
        }
        self.associated_call(&this, last, named, given, site)
    }

    /// The types of `Row(Row, u32)`.
    fn variant_fields(&self, variant: u32) -> Vec<&str> {
        let signature = self.index.header(variant);
        let inner = signature
            .split_once('(')
            .and_then(|(_, rest)| Some(&rest[..rest.rfind(')')?]));
        inner.map(list).unwrap_or_default()
    }

    /// The value of a local name; `None` where no such name is.
    #[expect(clippy::option_option, reason = "no name and no known value differ")]
    fn local(&self, name: &str, site: Site<'_>) -> Option<Option<String>> {
        let mut names = site.names;
        while let Some(named) = names {
            if let Some((_, value)) = named.names.iter().rev().find(|(known, _)| *known == name) {
                return Some(value.clone());
            }
            names = named.outer;
        }
        let line = self.line_of(name, site.byte);
        let bound = self
            .index
            .binding(self.file, site.scope, name, site.line, site.byte);
        match (line, bound) {
            (Some(line), bound)
                if bound.is_none_or(|bound| {
                    bound.value_byte == facts::NO_BYTE
                        || bound.value_byte < self.lines[line as usize].from
                }) =>
            {
                Some(self.line_value(line, name, site))
            }
            (_, Some(bound)) => Some(self.bound(bound, site)),
            _ => None,
        }
    }

    /// The innermost line that introduces a name for the place `byte`.
    fn line_of(&self, name: &str, byte: u32) -> Option<u32> {
        let lines = self.names.get(name)?;
        let behind = lines.partition_point(|&line| self.lines[line as usize].at < byte);
        lines[..behind]
            .iter()
            .rev()
            .take(LINES)
            .copied()
            .find(|&line| {
                let line = &self.lines[line as usize];
                line.from <= byte
                    && byte < line.to
                    && !matches!(line.kind, RustValueKind::Held | RustValueKind::Item)
            })
    }

    fn line_value(&self, number: u32, name: &str, site: Site<'_>) -> Option<String> {
        let (&known_name, _) = self.names.get_key_value(name)?;
        let key = (number, known_name);
        if let Some(value) = self.values.borrow().get(&key) {
            return value.clone();
        }
        let _deeper = self.enter()?;
        // A value that leads back to its own name says nothing.
        self.values.borrow_mut().insert(key, None);
        let line = self.lines[number as usize];
        let at = Site {
            scope: site.scope,
            line: line.line,
            byte: line.at,
            names: None,
        };
        let value = match line.kind {
            RustValueKind::Closure => self.closure_name(line, name, at),
            RustValueKind::Loop => {
                let item = self
                    .value(line.value, at)
                    .and_then(|value| self.item(&value));
                self.taken(line.pattern, item.as_deref(), name, at)
            }
            _ => {
                let value = (!line.value.is_empty()).then(|| self.value(line.value, at));
                let value = self.taken(line.pattern, value.flatten().as_deref(), name, at);
                self.with_later(number, name, value, at)
            }
        };
        if self.limited.get() {
            self.values.borrow_mut().remove(&key);
        } else {
            self.values.borrow_mut().insert(key, value.clone());
        }
        value
    }

    fn closure_name(&self, line: Line<'_>, name: &str, site: Site<'_>) -> Option<String> {
        *self.asked.borrow_mut() = None;
        if !line.value.is_empty() {
            self.value(line.value, site);
        }
        let takes = self.asked.borrow_mut().take().unwrap_or_default();
        let patterns = list(line.pattern).into_iter().enumerate();
        patterns
            .filter(|(_, pattern)| rust_text::names(pattern).contains(&name))
            .find_map(|(place, pattern)| {
                let value = takes.get(place).map(String::as_str);
                self.taken(pattern, value.filter(|value| *value != "_"), name, site)
            })
    }

    /// What later lines put into a value that says too little: `rows.push(row)`.
    fn with_later(
        &self,
        number: u32,
        name: &str,
        value: Option<String>,
        site: Site<'_>,
    ) -> Option<String> {
        let mut value = value?;
        if !value.contains('_') {
            return Some(value);
        }
        let holds = self.lines[number as usize];
        let lines = self.names.get(name)?;
        let behind = lines.partition_point(|&line| line <= number);
        for &line in lines[behind..].iter().take(LINES) {
            let line = self.lines[line as usize];
            if line.at >= holds.to || !value.contains('_') {
                break;
            }
            let at = Site {
                line: line.line,
                byte: line.at,
                ..site
            };
            let more = match line.kind {
                RustValueKind::Held => self.value(line.value, at),
                RustValueKind::Item => {
                    // `rows.entry(key).or_insert(row)`
                    let parts = match rust_text::entered(line.value) {
                        Some((key, row)) => vec![key, row],
                        None => list(line.value),
                    };
                    let parts: Vec<String> = parts
                        .into_iter()
                        .map(|part| self.value(part, at).unwrap_or_else(|| "_".to_owned()))
                        .collect();
                    let (head, _) = split(&value);
                    match parts.as_slice() {
                        _ if class_of(&value).is_some() => self.put_into(&value, &parts),

                        [one] if value.starts_with('[') => Some(format!("[{one}]")),
                        [one] => Some(format!("{head}<{one}>")),
                        [_, one] if value.starts_with('[') => Some(format!("[{one}]")),
                        [key, one] => Some(format!("{head}<{key},{one}>")),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(more) = more {
                value = filled(&value, &more);
            }
        }
        Some(value)
    }

    /// `Stack<Row>` for the `Stack<_>` that a `Row` is pushed into.
    fn put_into(&self, value: &str, parts: &[String]) -> Option<String> {
        let class = class_of(value)?;
        let method = ["push", "insert", "push_back", "push_front"]
            .iter()
            .find_map(|name| self.method_named(value, name))?;
        let names = self.open_variables(class);
        let place = self.written_in(method, Some(value), &names);
        let mut variables = Vec::new();
        for (value, (_, written)) in parts.iter().zip(parameters(self.index.header(method))) {
            matched(&self.plain(written, place, 0), value, &mut variables);
        }
        Some(self.with_arguments(class, &variables))
    }

    /// The value of a name that the readers bound.
    fn bound(&self, binding: &'a Binding, site: Site<'_>) -> Option<String> {
        let key = (binding.value_byte, binding.name.as_str());
        if let Some(value) = self.bindings.borrow().get(&key) {
            return value.clone();
        }
        let _deeper = self.enter()?;
        let site = Site {
            line: binding.line,
            byte: if binding.value_byte == facts::NO_BYTE {
                site.byte
            } else {
                binding.value_byte
            },
            ..site
        };
        // A value that leads back to its own name says nothing.
        let kept = binding.value_byte != facts::NO_BYTE;
        if kept {
            self.bindings.borrow_mut().insert(key, None);
        }
        let value = self.bound_value(binding, site).and_then(known);
        if self.limited.get() {
            self.bindings.borrow_mut().remove(&key);
        } else if kept {
            self.bindings.borrow_mut().insert(key, value.clone());
        }
        value
    }

    fn bound_value(&self, binding: &Binding, site: Site<'_>) -> Option<String> {
        let recorded = binding.type_name.as_str();
        if let Some(chain) = recorded.strip_prefix(facts::CHAIN_QUALIFIER_PREFIX) {
            return self.chained(None, chain.split(','), site);
        }
        if recorded.is_empty() || recorded.starts_with(facts::PATTERN_BINDING) {
            return None;
        }
        if binding.declared {
            return known(self.plain(recorded, self.here(site), 0));
        }
        if recorded.trim_end_matches('?').ends_with("()") {
            return self.value(recorded, site);
        }
        None
    }

    /// What `name` is in a pattern that takes a value apart.
    fn taken(
        &self,
        pattern: &str,
        value: Option<&str>,
        name: &str,
        site: Site<'_>,
    ) -> Option<String> {
        let _deeper = self.enter()?;
        let found = self.taken_apart(pattern, value, name, site);
        found.and_then(known)
    }

    fn taken_apart(
        &self,
        pattern: &str,
        value: Option<&str>,
        name: &str,
        site: Site<'_>,
    ) -> Option<String> {
        let alternatives = rust_text::alternatives(pattern);
        if alternatives.len() > 1 {
            return alternatives
                .into_iter()
                .filter(|pattern| rust_text::names(pattern).contains(&name))
                .find_map(|pattern| self.taken(pattern, value, name, site));
        }
        let pattern = rust_text::bare_pattern(pattern);
        if pattern == name {
            return value.map(str::to_owned);
        }
        if let Some((inner, written)) = rust_text::annotation(pattern) {
            let mut stated = self.plain(written, self.here(site), 0);
            if stated.contains('_')
                && let Some(value) = value
            {
                stated = match value.strip_prefix("Iterator<Item = ") {
                    Some(item) => {
                        rust_text::collected(&stated, item.strip_suffix('>').unwrap_or(item))
                    }
                    None => filled(&stated, value),
                };
            }
            return self.taken(inner, known(stated).as_deref().or(value), name, site);
        }
        if let Some((whole, inner)) = pattern.split_once('@') {
            if whole.trim() == name {
                return value.map(str::to_owned);
            }
            return self.taken(inner, value, name, site);
        }
        if let Some(inner) = pattern
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let parts = list(inner);
            let part = value
                .and_then(|value| value.strip_prefix('(')?.strip_suffix(')'))
                .map(list)
                .unwrap_or_default();
            return self.of_parts(&parts, name, site, part.len(), |place| {
                part.get(place).map(|part| (*part).to_owned())
            });
        }
        if let Some(inner) = pattern
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            for part in list(inner) {
                if !rust_text::names(part).contains(&name) {
                    continue;
                }
                if part.trim_end().ends_with("..") {
                    return value.map(str::to_owned);
                }
                let item = value.and_then(item_of).and_then(known);
                return self.taken(part, item.as_deref(), name, site);
            }
            return None;
        }
        let open = pattern.find(['(', '{'])?;
        let path = pattern[..open].trim();
        let inner = pattern[open + 1..].trim_end().strip_suffix([')', '}'])?;
        if pattern[open..].starts_with('(') {
            let parts = list(inner);
            match path {
                "Some" | "Ok" => {
                    let inner = value.and_then(|value| self.unwrapped(value));
                    return self.taken(parts.first()?, inner.as_deref(), name, site);
                }
                "Err" => {
                    let error = value.and_then(|value| match split(value) {
                        ("Result", arguments) => known((*arguments.get(1)?).to_owned()),
                        _ => None,
                    });
                    return self.taken(parts.first()?, error.as_deref(), name, site);
                }
                _ => {}
            }
            if let Some((variant, owner)) = self.variant(path, site) {
                let value = value.filter(|value| class_of(value) == Some(owner));
                let open = value.map_or_else(|| self.open_class(owner), str::to_owned);
                let fields = self.variant_fields(variant);
                return self.of_parts(&parts, name, site, fields.len(), |place| {
                    Some(self.held(owner, &open, fields.get(place)?))
                });
            }
            let class = self.class_named(path, value, site)?;
            let value = value.filter(|value| class_of(value) == Some(class));
            let open = value.map_or_else(|| self.open_class(class), str::to_owned);
            return self.of_parts(&parts, name, site, parts.len(), |place| {
                self.field(&open, &place.to_string())
            });
        }
        for part in list(inner) {
            let (field, inner) = part.split_once(':').unwrap_or((part, part));
            if !rust_text::names(inner).contains(&name) {
                continue;
            }
            let field = rust_text::bare_pattern(field);
            let found = if let Some((variant, owner)) = self.variant(path, site) {
                let value = value.filter(|value| class_of(value) == Some(owner));
                let open = value.map_or_else(|| self.open_class(owner), str::to_owned);
                self.index
                    .written_field(variant, field)
                    .map(|written| self.held(owner, &open, written))
            } else {
                let class = self.class_named(path, value, site)?;
                let value = value.filter(|value| class_of(value) == Some(class));
                let open = value.map_or_else(|| self.open_class(class), str::to_owned);
                self.field(&open, field)
            };
            return self.taken(inner, found.and_then(known).as_deref(), name, site);
        }
        None
    }

    fn class_named(&self, path: &str, value: Option<&str>, site: Site<'_>) -> Option<u32> {
        if path == "Self" {
            return class_of(&self.this(site)?);
        }
        let named = class_of(&self.plain(path, self.here(site), 0));
        named.or_else(|| class_of(value?))
    }

    /// The part of `(a, .., b)` that has the name, of a value with so many parts.
    fn of_parts(
        &self,
        parts: &[&str],
        name: &str,
        site: Site<'_>,
        count: usize,
        part_of: impl Fn(usize) -> Option<String>,
    ) -> Option<String> {
        let rest = parts.iter().position(|part| part.trim() == "..");
        let place = parts
            .iter()
            .position(|part| rust_text::names(part).contains(&name))?;
        let of_value = match rest {
            Some(rest) if place > rest => count.checked_sub(parts.len() - place)?,
            _ => place,
        };
        let value = part_of(of_value).and_then(known);
        self.taken(parts[place], value.as_deref(), name, site)
    }

    /// A written type in the words of all files.
    fn plain(&self, written: &str, place: Written<'_>, depth: u32) -> String {
        let unknown = || "_".to_owned();
        if depth > 12 {
            return unknown();
        }
        let written = written
            .strip_prefix(facts::FULL_TYPE_PREFIX)
            .unwrap_or(written);
        if let Some(element) = written.strip_prefix("elements:") {
            return format!("[{}]", self.plain(element, place, depth + 1));
        }
        let written = rust_text::pointee(written);
        let next = |written: &str| self.plain(written, place, depth + 1);
        if written.is_empty() || written == "_" {
            return unknown();
        }
        if written.starts_with(['#', '$']) {
            return written.to_owned();
        }
        let bounds = rust_text::bounds(written);
        if bounds.len() > 1 {
            let bound = bounds.into_iter().map(next).find(|bound| bound != "_");
            return bound.unwrap_or_else(unknown);
        }
        if let Some(inner) = written
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let parts = list(inner);
            if let [one] = parts.as_slice()
                && !inner.trim_end().ends_with(',')
            {
                return next(one);
            }
            let parts: Vec<String> = parts.into_iter().map(next).collect();
            return format!("({})", parts.join(","));
        }
        if let Some(inner) = written
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let element = rust_text::element(inner);
            return format!("[{}]", next(element));
        }
        if let Some((takes, gives)) = rust_text::function(written) {
            let takes: Vec<String> = takes.into_iter().map(next).collect();
            return format!("Fn({})->{}", takes.join(","), next(gives));
        }
        if let Some((value, _, name)) = rust_text::projection(written) {
            return self.associated(&next(value), name);
        }
        let (head, inner) = match written.split_once('<') {
            Some((head, inner)) => match inner.strip_suffix('>') {
                Some(inner) => (head.trim_end_matches("::"), inner),
                // `Rows<Row>::Item`
                None => return unknown(),
            },
            None => (written, ""),
        };
        let arguments = || -> Vec<String> {
            let parts = list(inner).into_iter();
            parts
                .filter(|part| !part.starts_with('\''))
                .map(|part| match rust_text::stated(part) {
                    Some((name, written)) => format!("{name} = {}", next(written)),
                    None => self.argument(part, place, depth + 1),
                })
                .collect()
        };
        let parts = split_path(head);
        let last = parts.map_or(head, |(_, name)| name).trim();
        if head == "Self" {
            if let Some(this) = place.this {
                return this.to_owned();
            }
            let owners = self.index.owner_type(place.file, place.scope);
            return match owners.as_deref() {
                Some(&[owner]) => self
                    .in_own_impl(owner, place)
                    .unwrap_or_else(|| self.open_class(owner)),
                _ => unknown(),
            };
        }
        if head == last {
            if let Some((_, value)) = place.variables.iter().find(|(name, _)| name == head) {
                return value.clone();
            }
            if let Some(types) = self.index.rust_owner_bound(place.file, place.scope, head) {
                return self.bounded(head, &types, place, depth);
            }
        } else if let Some((value, name)) = parts
            && (value == "Self"
                || place.variables.iter().any(|(known, _)| known == value)
                || self
                    .index
                    .rust_owner_bound(place.file, place.scope, value)
                    .is_some())
        {
            return self.associated(&next(value), name);
        }
        if matches!(
            last,
            "Box"
                | "Arc"
                | "Rc"
                | "Pin"
                | "Cow"
                | "NonNull"
                | "LazyLock"
                | "LazyCell"
                | "ManuallyDrop"
        ) && !inner.is_empty()
        {
            let mut parts = list(inner).into_iter();
            return parts
                .find(|part| !part.starts_with('\''))
                .map_or_else(unknown, next);
        }
        let named = self.index.resolve_type(
            place.file,
            None,
            place.scope,
            &crate::extract::engine::type_name(head),
        );
        // `io::Error` is no `type Error` of a trait of the project.
        let named = named.filter(|(types, _)| {
            head == last
                || !types.iter().all(|&id| {
                    let record = &self.index.symbols[id as usize];
                    record.kind == SymKind::Alias && record.parent != NONE
                })
        });
        let own = self.index.rust_project_path(place.file, head);
        if own && !matches!(named, Some((_, Confidence::Exact))) {
            // The path is not followed, inside of a macro for one: the name has to be the only one.
            let rooted = ["crate::", "self::", "super::"]
                .iter()
                .any(|root| head.starts_with(root));
            let of_name = self.index.by_name.get(last).into_iter().flatten();
            let types =
                of_name.filter(|&&symbol| self.index.symbols[symbol as usize].kind.is_type());
            if !rooted || types.take(2).count() != 1 {
                return unknown();
            }
        }
        let standard = !own && rust_text::is_standard(last);
        match named {
            Some((types, confidence))
                if !(standard
                    && (confidence == Confidence::Inferred || head.starts_with("std::"))) =>
            {
                let &[class] = types.as_slice() else {
                    return unknown();
                };
                let record = &self.index.symbols[class as usize];
                if record.kind == SymKind::Alias {
                    let Some(target) = crate::domain::rust_text::aliased(&record.signature) else {
                        return unknown();
                    };
                    let given = arguments();
                    let variables: Vec<(String, String)> = generics(self.index.header(class))
                        .into_iter()
                        .map(str::to_owned)
                        .zip(given)
                        .collect();
                    let mut place = self.written_in(class, None, &variables);
                    // `type Row<T> = page::Row<T>;` names another `Row` than itself.
                    let path = target.split('<').next().unwrap_or(target);
                    if record.parent == NONE
                        && split_path(path).is_some_and(|(_, name)| name == record.name.as_str())
                    {
                        place.scope = None;
                    }
                    return self.plain(target, place, depth + 1);
                }
                let given = arguments();
                if given.is_empty() {
                    return self.open_class(class);
                }
                format!("#{class}<{}>", given.join(","))
            }
            _ => {
                let given = arguments();
                match last {
                    "Vec" | "VecDeque" | "LinkedList" | "BinaryHeap" | "ThinVec" => {
                        format!("[{}]", given.first().map_or("_", String::as_str))
                    }
                    "SmallVec" | "ArrayVec" => match given.first() {
                        Some(array) if array.starts_with('[') => array.clone(),
                        Some(one) => format!("[{one}]"),
                        None => "[_]".to_owned(),
                    },
                    "IntoIterator" | "DoubleEndedIterator" | "ExactSizeIterator" => {
                        format!("Iterator<{}>", given.join(","))
                    }
                    "HashMap" | "BTreeMap" if given.is_empty() => format!("{last}<_,_>"),
                    "HashSet" | "BTreeSet" | "Option" if given.is_empty() => format!("{last}<_>"),
                    "AsRef" | "Into" | "Borrow" if given.len() == 1 => given[0].clone(),
                    _ if given.is_empty() => {
                        if standard || last.starts_with(|ch: char| ch.is_ascii_lowercase()) {
                            last.to_owned()
                        } else if last == "String" {
                            "String".to_owned()
                        } else {
                            unknown()
                        }
                    }
                    _ => format!("{last}<{}>", given.join(",")),
                }
            }
        }
    }

    /// A type argument; of a name that nothing declares the name (`UNDECLARED`).
    fn argument(&self, written: &str, place: Written<'_>, depth: u32) -> String {
        let value = self.plain(written, place, depth);
        let parameter = || {
            place.variables.iter().any(|(name, _)| name == written)
                || place.scope.is_some_and(|scope| {
                    self.index
                        .rust_generic_parameters
                        .get(&(place.file, scope))
                        .is_some_and(|names| names.iter().any(|name| **name == *written))
                })
        };
        let named = written.starts_with(|ch: char| ch.is_ascii_uppercase())
            && written
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if value == "_" && named && written != "Self" && !parameter() {
            return format!("{UNDECLARED}{written}");
        }
        value
    }

    /// What is known of a type parameter: the function type or the trait that bounds it.
    fn bounded(&self, name: &str, types: &Ids, place: Written<'_>, depth: u32) -> String {
        let mut scope = place.scope;
        while let Some(local) = scope {
            let symbol = self.index.base[place.file as usize] + local;
            if let Some(bound) = bound_of(self.index.header(symbol), name)
                && (rust_text::is_function(bound)
                    || bound.contains('=')
                    // `as_ref()` gives what it names; a list in it is none of the value.
                    || ["AsRef<", "Borrow<", "Into<"].iter().any(|it| {
                        bound
                            .strip_prefix(it)
                            .is_some_and(|held| !held.trim_start().starts_with('['))
                    }))
            {
                return self.plain(bound, place, depth + 1);
            }
            scope = self
                .index
                .facts(place.file)
                .and_then(|facts| facts.symbols.get(local as usize)?.parent);
        }
        self.of_bounds(types)
    }

    /// A value of which its traits are known: with `T: Read + Write` the method asked for decides.
    fn of_bounds(&self, traits: &[u32]) -> String {
        let Some((&first, others)) = traits.split_first() else {
            return "_".to_owned();
        };
        if others.is_empty() {
            return self.open_class(first);
        }
        let others: Vec<String> = others.iter().map(|id| format!("{ALSO}#{id}")).collect();
        format!("#{first}<{}>", others.join(","))
    }
}
