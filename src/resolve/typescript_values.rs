//! What TypeScript containers hold: `this.tries[0].insert()`, `chunks.get(id)!.render()`,
//! `for (const [id, chunk] of chunks)`. A container keeps its written type; each step reads the
//! part of the text it leads to. Such edges are inferred, except in a loop over a declared list.

use super::chains::{self, Step};
use super::{
    Binding, Confidence, Cow, DepthGuard, Ids, Imports, Index, Outcome, Receiver, Ref, facts,
    receiver_call,
};
use crate::domain::facts::SymKind;
use crate::domain::typescript_text::{self, Container};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

mod generics;
use generics::{Given, given_as};

/// A type as written in a file, and what the type parameters in it stand for.
#[derive(Clone)]
struct Written<'a> {
    text: Cow<'a, str>,
    file: u32,
    scope: Option<u32>,
    given: Given,
}

/// An object literal or function and where it stands.
#[derive(Clone)]
struct Code {
    text: Rc<str>,
    file: u32,
    scope: Option<u32>,
    line: u32,
    byte: u32,
}

/// What an expression has reached.
#[derive(Clone)]
enum Held<'a> {
    Types(Ids),
    /// `Box<Row>`: a class and what its type parameters stand for.
    Applied(u32, Given),
    /// `(id: number) => Row`
    Function(Written<'a>),
    /// A declared function or method, and what the type parameters around it stand for.
    Callable(u32, Given),
    /// `typeof Row`, `new () => Row`: what makes objects.
    Maker(Box<Held<'a>>),
    Container(Written<'a>),
    /// A list whose element no type names: `rows.map((row) => row.next())`.
    List(Box<Held<'a>>),
    /// `{ row: new Row() }` or `=>` in front of what a function gives.
    Code(Code),
    /// `[load(), 1]`; the parts of which nothing is known are `None`.
    Parts(Vec<Option<Held<'a>>>),
}

impl<'a> Written<'a> {
    /// Another type written at the same place.
    fn with(&self, text: &str) -> Written<'a> {
        Written {
            text: text.to_owned().into(),
            file: self.file,
            scope: self.scope,
            given: self.given.clone(),
        }
    }

    fn kept(self) -> Written<'static> {
        Written {
            text: Cow::Owned(self.text.into_owned()),
            file: self.file,
            scope: self.scope,
            given: self.given,
        }
    }
}

impl Held<'_> {
    /// The same without a loan, so that it can be remembered.
    fn kept(self) -> Held<'static> {
        match self {
            Held::Types(types) => Held::Types(types),
            Held::Applied(class, given) => Held::Applied(class, given),
            Held::Maker(made) => Held::Maker(Box::new(made.kept())),
            Held::Code(code) => Held::Code(code),
            Held::Function(written) => Held::Function(written.kept()),
            Held::Callable(symbol, given) => Held::Callable(symbol, given),
            Held::Container(written) => Held::Container(written.kept()),
            Held::List(element) => Held::List(Box::new(element.kept())),
            Held::Parts(parts) => {
                Held::Parts(parts.into_iter().map(|part| part.map(Held::kept)).collect())
            }
        }
    }

    /// The classes of a value that is no container.
    fn types(self) -> Option<Ids> {
        match self {
            Held::Types(types) => Some(types),
            Held::Applied(class, _) => Some(smallvec::smallvec![class]),
            _ => None,
        }
    }
}

thread_local! {
    /// Hash of the last call whose receiver nothing is known of.
    static UNKNOWN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// What the values of variables of the file in work give; each is followed once.
    static BOUND_VALUES: std::cell::RefCell<
        super::known::Known<super::AskedBinding, Option<Held<'static>>>,
    > = std::cell::RefCell::default();
}

/// Forgets the values of the previous file.
pub(super) fn forget_values() {
    super::known::clear(&BOUND_VALUES);
    UNKNOWN.set(0);
}

/// Where an expression stands.
#[derive(Clone, Copy)]
struct Site<'i> {
    file: u32,
    imports: &'i Imports,
    reference: &'i Ref,
}

fn is_list(held: &Held<'_>) -> bool {
    match held {
        Held::List(_) | Held::Parts(_) => true,
        Held::Container(list) => {
            matches!(
                typescript_text::container(&list.text),
                Some(Container::List(_))
            )
        }
        _ => false,
    }
}

const PRIMITIVES: [&str; 7] = [
    "string", "number", "boolean", "bigint", "symbol", "true", "false",
];

/// Functions of the standard library that turn a container into a list of its parts.
const LISTED: [(&str, &str); 5] = [
    ("Promise.all", WAITED),
    ("Object.values", "values"),
    ("Object.entries", "entries"),
    ("Object.keys", "keys"),
    ("Array.from", "slice"),
];

const WAITED: &str = "all";

/// `Awaited` and `X` of `Awaited<X>` or `Promise<X>`, whose value every use waits for, `ReturnType` and `typeof make` of `ReturnType<typeof make>`.
fn computed(text: &str) -> Option<(&str, &str)> {
    let (name, rest) = text.split_once('<')?;
    matches!(name, "Awaited" | "Promise" | "PromiseLike" | "ReturnType")
        .then_some((name, rest.strip_suffix('>')?.trim()))
}

/// The written type of what one step of a container leads to.
fn part(text: &str, step: Step<'_>) -> Option<String> {
    let list = |element: &str| format!("({element})[]");
    // `[name: string, store?: Store, ...rest: Disk[]]`
    let tuple = |parts: &[&str], position: usize| {
        let (part, rest) = match parts.get(position) {
            Some(part) if !part.starts_with("...") => (*part, false),
            _ => (parts.last()?.strip_prefix("...")?, true),
        };
        let part = typescript_text::split(part, b':').pop()?;
        match typescript_text::container(part) {
            Some(Container::List(element)) if rest => Some(element.to_owned()),
            _ => (!rest).then(|| part.trim_end_matches('?').to_owned()),
        }
    };
    if let Some(position) = step.name.strip_prefix(facts::STEP_TUPLE_PART) {
        return match typescript_text::container(text)? {
            Container::Tuple(parts) => tuple(&parts, position.parse().ok()?),
            Container::List(element) => Some(element.to_owned()),
            _ => None,
        };
    }
    Some(
        match (typescript_text::container(text)?, step.name, step.call) {
            (Container::List(element), facts::STEP_INDEX | facts::STEP_ITEM, _)
            | (Container::List(element), "at" | "find" | "findLast" | "pop" | "shift", true) => {
                element.to_owned()
            }
            (
                Container::List(_),
                "filter" | "slice" | "concat" | "reverse" | "sort" | "splice" | "toSorted"
                | "toReversed" | "toSpliced" | "values",
                true,
            ) => text.to_owned(),
            (Container::List(element), "entries", true) => list(&format!("[number, {element}]")),
            (Container::Tuple(parts), facts::STEP_INDEX | facts::STEP_ITEM, _) => {
                match step.callback.parse() {
                    Ok(position) => tuple(&parts, position)?,
                    Err(_) => {
                        let parts: Option<Vec<String>> = (0..parts.len())
                            .map(|position| tuple(&parts, position))
                            .collect();
                        parts?.join(" | ")
                    }
                }
            }
            (Container::Map(_, value), "get", true)
            | (Container::Record(_, value), facts::STEP_INDEX, _) => value.to_owned(),
            (Container::Map(key, value), facts::STEP_ITEM, _) => format!("[{key}, {value}]"),
            (Container::Map(key, value) | Container::Record(key, value), "entries", true) => {
                list(&format!("[{key}, {value}]"))
            }
            (Container::Map(_, value) | Container::Record(_, value), "values", true) => list(value),
            (Container::Map(key, _) | Container::Record(key, _), "keys", true) => list(key),
            (Container::Record(_, value), name, false) if !name.starts_with('#') => {
                value.to_owned()
            }
            (Container::Object(object), name, false) => {
                match typescript_text::member_type(object, name) {
                    Some(declared) => declared.to_owned(),
                    None => typescript_text::member_function(object, name)?,
                }
            }
            _ => return None,
        },
    )
}

/// The part a callback of `method` receives as parameter `position`.
fn received<'t>(text: &'t str, method: &str, position: usize) -> Option<&'t str> {
    match (typescript_text::container(text)?, method, position) {
        (Container::List(element), method, 0) if typescript_text::visits(method) => Some(element),
        (Container::List(element), "sort" | "toSorted", 0 | 1)
        | (Container::List(element), "reduce" | "reduceRight", 1) => Some(element),
        (Container::Map(_, value), "forEach", 0) => Some(value),
        (Container::Map(key, _), "forEach", 1) => Some(key),
        _ => None,
    }
}

impl<'a> Index<'a> {
    /// What a type written in the project stands for; `None` unless each alternative is a type of
    /// the project or the whole is a standard container.
    fn held(&self, written: Written<'a>) -> Option<Held<'a>> {
        let Written {
            text,
            file,
            scope,
            given,
        } = written;
        let text = match text.strip_prefix(facts::FULL_TYPE_PREFIX) {
            Some(full) => Cow::Owned(full.to_owned()),
            None => text,
        };
        let same = |text: &str| Written {
            text: text.to_owned().into(),
            file,
            scope,
            given: given.clone(),
        };
        if let Some(inner) = typescript_text::unwrapped_utility(&text) {
            return self.held(same(inner));
        }
        if let Some((name, inner)) = computed(&text) {
            let _guard = DepthGuard::enter()?;
            if name != "ReturnType" {
                return self.held(same(inner));
            }
            let function = inner.strip_prefix("typeof ")?;
            let reference = receiver_call("", scope, u32::MAX, facts::NO_BYTE);
            let imports = self.file_imports.get(file as usize)?;
            return self.held_expression(file, imports, &reference, &format!("{function}()"));
        }
        if let Some(props) = typescript_text::component_props(&text)
            && self.resolve_type(file, None, scope, "FC").is_none()
        {
            return Some(Held::Function(same(&format!("(props: {props}) => void"))));
        }
        // `s = signal(row)` of a class
        if let Some(value) = text.strip_prefix(facts::TYPEOF_PREFIX) {
            let reference = receiver_call("", scope, u32::MAX, facts::NO_BYTE);
            let imports = self.file_imports.get(file as usize)?;
            // `Row: typeof Row`
            if value.starts_with(char::is_uppercase)
                && typescript_text::plain_name(value).is_some()
                && let Some((types, _)) = self.resolve_type(file, None, scope, value)
            {
                return Some(Held::Maker(Box::new(Held::Types(types))));
            }
            return self.held_expression(file, imports, &reference, value);
        }
        if let Some(made) = typescript_text::made(&text) {
            let _guard = DepthGuard::enter()?;
            return Some(Held::Maker(Box::new(self.held(same(made))?)));
        }
        if typescript_text::function_type(&text).is_some() {
            return Some(Held::Function(same(&text)));
        }
        if let Some((owner, member)) = typescript_text::indexed_access(&text) {
            let _guard = DepthGuard::enter()?;
            let owner = self.held(same(owner))?;
            let imports = self.file_imports.get(file as usize)?;
            let site = Site {
                file,
                imports,
                reference: &receiver_call("", scope, u32::MAX, facts::NO_BYTE),
            };
            return self.held_step(owner, Step::field(member), site);
        }
        if typescript_text::container(&text).is_some() {
            let name = text
                .ends_with('>')
                .then(|| text.split_once('<').map(|(name, _)| name.trim()))
                .flatten();
            let shadowed = name.is_some_and(|name| {
                typescript_text::plain_name(name).is_some()
                    && (self.imports_name(file, name)
                        || self.resolve_type(file, None, scope, name).is_some())
            });
            return (!shadowed).then_some(Held::Container(Written {
                text,
                file,
                scope,
                given,
            }));
        }
        let arms = text
            .strip_prefix(facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX)
            .unwrap_or(&text);
        let arms = typescript_text::arms(arms);
        // `{ ok: true; value: Row } | { ok: false }`
        let object = |arm: &&str| arm.starts_with('{');
        if arms.len() > 1 && arms.iter().all(object) {
            return Some(Held::Container(same(&text)));
        }
        let mut types = Ids::new();
        for &arm in &arms {
            // `Store | Promise<Store>`
            let arm = computed(arm)
                .filter(|(name, _)| *name != "ReturnType")
                .map_or(arm, |(_, inner)| inner);
            // `Raw | (Partial<Raw> & Heads)`
            let bracket = arm.strip_prefix('(').and_then(|it| it.strip_suffix(')'));
            let arm = bracket.map_or(arm, str::trim);
            // `string | Store`: only the store has members of the project.
            if PRIMITIVES.contains(&arm) {
                continue;
            }
            // `Row & { size: number }`
            let parts = typescript_text::intersected(arm);
            if parts.len() > 1 {
                let plain = parts
                    .iter()
                    .filter_map(|part| typescript_text::plain_name(part));
                let found = plain.filter_map(|part| self.resolve_type(file, None, scope, part));
                types.extend(found.flat_map(|(types, _)| types));
                continue;
            }
            if let Some(value) = given_as(&given, arm) {
                match value.clone() {
                    Held::Types(found) => types.extend(found),
                    value if arms.len() == 1 => return Some(value),
                    value => types.extend(value.types()?),
                }
                continue;
            }
            let name = typescript_text::plain_name(arm)?;
            let Some((found, _)) = self.resolve_type(file, None, scope, name) else {
                // `<T extends { row: Row }>`
                let bound = self.written_bound(file, scope, name)?;
                let _guard = DepthGuard::enter()?;
                return self.held(same(bound));
            };
            if arms.len() == 1
                && let &[class] = found.as_slice()
                && name.len() < arm.len()
            {
                let given = self.type_arguments(class, &same(arm));
                return Some(self.applied(class, given));
            }
            types.extend(found);
        }
        types.sort_unstable();
        types.dedup();
        (!types.is_empty()).then(|| self.held_types(types))
    }

    /// A class with what its type parameters stand for; an alias as the type that it names.
    fn applied(&self, class: u32, given: Given) -> Held<'a> {
        let symbol = &self.symbols[class as usize];
        let scope = Some(class - self.base[symbol.file as usize]);
        let written = |text: String| Written {
            text: text.into(),
            file: symbol.file,
            scope,
            given: given.clone(),
        };
        if symbol.kind == SymKind::Alias {
            let aliased = self
                .aliased(class)
                .zip(DepthGuard::enter())
                .and_then(|(text, _guard)| self.held(written(text.into_owned())));
            if let Some(held) = aliased {
                return held;
            }
        }
        // `interface Stores<T> { [name: string]: T }`
        if let Some(value) = self.index_signature(class) {
            return Held::Container(written(format!("Record<string, {value}>")));
        }
        match given {
            Some(_) => Held::Applied(class, given),
            None => Held::Types(smallvec::smallvec![class]),
        }
    }

    /// The value type of an interface whose only member is an index signature.
    fn index_signature(&self, owner: u32) -> Option<&'a str> {
        self.field_types
            .get(&(owner, facts::INDEX_SIGNATURE))?
            .strip_prefix(facts::FULL_TYPE_PREFIX)
    }

    /// `import { Map } from "immutable"` hides the standard one.
    fn imports_name(&self, file: u32, name: &str) -> bool {
        self.facts(file).is_some_and(|facts| {
            facts.imports.iter().any(|import| match &import.alias {
                Some(alias) => **alias == *name,
                None => import.names.iter().any(|imported| **imported == *name),
            })
        })
    }

    /// The type behind `type Handler<T> = ..`. The signature of an alias ends before its first
    /// object type; what a function type takes is kept whole beside it.
    fn aliased(&self, alias: u32) -> Option<Cow<'_, str>> {
        let text = typescript_text::alias_value(&self.symbols[alias as usize].signature);
        if text.is_none_or(|text| typescript_text::function_type(text).is_none())
            && let Some((_, parameters)) = self.function_alias(alias)
        {
            return Some(format!("({parameters} => unknown").into());
        }
        text.map(Cow::from)
    }

    /// `E extends Env = {}>` and `c: Context<E>, next: Next)` of an alias of a function type.
    fn function_alias(&self, alias: u32) -> Option<(&str, &str)> {
        self.source_identity_of_symbol(alias)?
            .strip_prefix("ts-params:")?
            .split_once("=(")
    }

    /// The names of the type parameters of a class, interface or alias.
    fn parameter_names(&self, class: u32) -> Option<Vec<&str>> {
        let symbol = &self.symbols[class as usize];
        let written = typescript_text::declared_parameters(&symbol.signature);
        if let Some((names, ..)) = written {
            return Some(names);
        }
        let (list, _) = (symbol.kind == SymKind::Alias).then(|| self.function_alias(class))??;
        typescript_text::type_parameter_names(list).map(|(names, _)| names)
    }

    /// Types, or the container that `type Stores = Map<string, Store>` names.
    fn held_types(&self, types: Ids) -> Held<'a> {
        if let &[alias] = types.as_slice()
            && self.symbols[alias as usize].kind == SymKind::Alias
            && let Some(text) = self.aliased(alias)
        {
            let file = self.symbols[alias as usize].file;
            let scope = Some(alias - self.base[file as usize]);
            let written = Written {
                text: text.clone().into_owned().into(),
                file,
                scope,
                given: None,
            };
            if typescript_text::container(&text).is_some() {
                return Held::Container(written);
            }
            // `type Rows = Box<Row>`, `type Make = () => Row`
            if (text.ends_with('>') || text.contains("=>") || text.starts_with('{'))
                && let Some(_guard) = DepthGuard::enter()
                && let Some(held) = self.held(written)
            {
                return held;
            }
        }
        if let &[owner] = types.as_slice()
            && let symbol = &self.symbols[owner as usize]
            && !symbol.signature.contains('<')
            && let Some(value) = self.index_signature(owner)
        {
            return Held::Container(Written {
                text: format!("Record<string, {value}>").into(),
                file: symbol.file,
                scope: Some(owner - self.base[symbol.file as usize]),
                given: None,
            });
        }
        Held::Types(types)
    }

    /// The same as written, empty without a constraint.
    fn written_bound(&self, file: u32, scope: Option<u32>, name: &str) -> Option<&str> {
        let facts = self.facts(file)?;
        super::scope_chain(facts, scope).find_map(|local| {
            let symbol = self
                .symbols
                .get((self.base[file as usize] + local) as usize)?;
            if !symbol.signature.contains('<') {
                return None;
            }
            typescript_text::type_parameter_bound(&symbol.signature, name)
        })
    }

    /// The constraint of the type parameter `name` around a place: `Row` for `T extends Row`.
    /// `Some(None)` where it says nothing; `None` where no such parameter hides the types.
    pub(super) fn typescript_bound(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
    ) -> Option<Option<Ids>> {
        let bound = self.written_bound(file, scope, name)?;
        let Some(_guard) = DepthGuard::enter() else {
            return Some(None);
        };
        let types: Ids = typescript_text::intersected(bound)
            .into_iter()
            .filter_map(|part| {
                let part = typescript_text::unwrapped_utility(part).unwrap_or(part);
                let part = typescript_text::plain_name(part).filter(|part| *part != name)?;
                self.resolve_type(file, None, scope, part)
            })
            .flat_map(|(types, _)| types)
            .collect();
        Some((!types.is_empty()).then_some(types))
    }

    /// One element of a list.
    fn element(&self, held: &Held<'a>) -> Option<Held<'a>> {
        match held {
            Held::List(element) => Some((**element).clone()),
            Held::Parts(parts) => {
                let mut all = Ids::new();
                for part in parts.iter().flatten() {
                    match part {
                        part if parts.len() == 1 => return Some(part.clone()),
                        part => all.extend(part.clone().types()?),
                    }
                }
                all.sort_unstable();
                all.dedup();
                (!all.is_empty()).then_some(Held::Types(all))
            }
            Held::Container(written) => {
                let text = received(&written.text, "forEach", 0)?;
                self.held(written.with(text))
            }
            _ => None,
        }
    }

    /// What the parameter `position` of a callback that `method` of `held` calls is.
    fn visited(&self, held: &Held<'a>, method: &str, position: usize) -> Option<Held<'a>> {
        match held {
            Held::Container(written) if method != "then" => {
                let text = received(&written.text, method, position)?;
                self.held(written.with(text))
            }
            Held::List(_) | Held::Parts(_) if method != "then" => {
                (typescript_text::visits(method) && position == 0).then(|| self.element(held))?
            }
            // The value of a promise; a type of the project may have a `then` of its own.
            Held::Types(types) => (method == "then"
                && position == 0
                && types
                    .iter()
                    .all(|&part| self.members(part, method).is_empty()))
            .then(|| held.clone()),
            Held::Applied(class, _) => {
                (method == "then" && position == 0 && self.members(*class, method).is_empty())
                    .then(|| held.clone())
            }
            Held::Function(_) | Held::Callable(..) | Held::Maker(_) | Held::Code(_) => None,
            _ => (position == 0).then(|| held.clone()),
        }
    }

    /// What the callback of `rows.map((row) => row.next())` gives back.
    fn given_back(&self, held: &Held<'a>, step: Step<'_>, site: Site<'_>) -> Option<Held<'a>> {
        let _guard = DepthGuard::enter()?;
        let (parameter, value) = typescript_text::callback_value(step.callback)?;
        let steps = chains::indexed_steps(value);
        if let Some((first, rest)) = steps.as_ref().and_then(|steps| steps.split_first())
            && first.name == parameter
            && !first.call
        {
            let mut value = self.visited(held, step.name, 0)?;
            for step in rest {
                value = self.held_step(value, *step, site)?;
            }
            return Some(value);
        }
        self.held_expression(site.file, site.imports, site.reference, value)
    }

    fn held_step(&self, held: Held<'a>, step: Step<'_>, site: Site<'_>) -> Option<Held<'a>> {
        if step.call && !step.callback.is_empty() {
            match step.name {
                "map" if is_list(&held) => {
                    return Some(Held::List(Box::new(self.given_back(&held, step, site)?)));
                }
                "flatMap" if is_list(&held) => {
                    let given = self.given_back(&held, step, site)?;
                    return Some(Held::List(Box::new(self.element(&given)?)));
                }
                "then" if self.visited(&held, "then", 0).is_some() => {
                    return self.given_back(&held, step, site);
                }
                _ => {}
            }
        }
        if step.name == facts::STEP_RESULT {
            return self.run_held(held, false);
        }
        if step.name == facts::STEP_CONSTRUCTOR {
            let class = *held.types()?.first()?;
            let constructor = *self.members(class, "constructor").first()?;
            return Some(Held::Callable(constructor, None));
        }
        if let Some(position) = step.name.strip_prefix(facts::STEP_PARAMETER)
            && !matches!(held, Held::Function(_))
        {
            return self.declared_parameter(&held, position.parse().ok()?);
        }
        let (types, given) = match held {
            Held::Types(types) => (types, None),
            Held::Applied(class, given) => (smallvec::smallvec![class], given),
            Held::Callable(..) => return None,
            Held::Code(code) => {
                let value = self.code_member(&code, step.name)?;
                return if step.call {
                    self.run_held(value, step.made)
                } else {
                    Some(value)
                };
            }
            // `kind.make()` of `kind: typeof Row`
            Held::Maker(made) => match *made {
                Held::Applied(class, _) => (smallvec::smallvec![class], None),
                made => (made.types()?, None),
            },
            Held::Parts(parts) if step.name.starts_with(facts::STEP_TUPLE_PART) => {
                let position: usize = step.name[facts::STEP_TUPLE_PART.len()..].parse().ok()?;
                return parts.into_iter().nth(position)?;
            }
            Held::List(_) | Held::Parts(_) => {
                return match (step.name, step.call) {
                    (facts::STEP_INDEX, _) => match (&held, step.callback.parse::<usize>()) {
                        (Held::Parts(parts), Ok(position)) => parts.get(position)?.clone(),
                        _ => self.element(&held),
                    },
                    (facts::STEP_ITEM, _)
                    | ("at" | "find" | "findLast" | "pop" | "shift", true) => self.element(&held),
                    (
                        "filter" | "slice" | "concat" | "reverse" | "sort" | "splice" | "toSorted"
                        | "toReversed" | "toSpliced" | "values",
                        true,
                    ) => Some(Held::List(Box::new(self.element(&held)?))),
                    ("flat", true) => {
                        let inner = self.element(&held)?;
                        Some(Held::List(Box::new(self.element(&inner).unwrap_or(inner))))
                    }
                    (name, false) if name.starts_with(facts::STEP_TUPLE_PART) => {
                        self.element(&held)
                    }
                    _ => None,
                };
            }
            Held::Container(written) if step.name == "flat" && step.call => {
                let held = Held::Container(written);
                let inner = self.element(&held)?;
                return Some(Held::List(Box::new(self.element(&inner).unwrap_or(inner))));
            }
            Held::Container(written) => {
                let arms = typescript_text::arms(&written.text);
                if arms.len() > 1 {
                    let parts = arms.iter().filter_map(|arm| part(arm, step));
                    let mut found: Vec<Held<'a>> = parts
                        .filter_map(|text| self.held(written.with(&text)))
                        .collect();
                    if found.len() < 2 {
                        return found.pop();
                    }
                    let mut types = Ids::new();
                    for held in found {
                        types.extend(held.types()?);
                    }
                    types.sort_unstable();
                    types.dedup();
                    return Some(Held::Types(types));
                }
                let text = part(&written.text, step)?;
                return self.held(written.with(&text));
            }
            Held::Function(written) => {
                let position = step
                    .name
                    .strip_prefix(facts::STEP_PARAMETER)?
                    .parse()
                    .ok()?;
                let (parameters, _) = typescript_text::function_type(&written.text)?;
                let declared = super::typescript_function_parameter(parameters, position)?;
                return self.held(written.with(&declared));
            }
        };
        // `row[$state]` of `[$state]: State`
        if step.name == facts::STEP_INDEX && typescript_text::plain_name(step.callback).is_some() {
            let key = format!("[{}]", step.callback);
            return types.iter().find_map(|&part| {
                self.declaring_types(part).into_iter().find_map(|owner| {
                    let declared = *self.field_types.get(&(owner, key.as_str()))?;
                    let file = self.symbols[owner as usize].file;
                    self.held(Written {
                        text: declared.into(),
                        file,
                        scope: Some(owner - self.base[file as usize]),
                        given: self.given_above(part, &given, owner),
                    })
                })
            });
        }
        let types = match self.alias_arms(&types) {
            Some(arms) => arms.into_iter().flatten().collect(),
            None => types,
        };
        let declared = types.iter().find_map(|&part| {
            if !step.call {
                let field = self.declaring_types(part).into_iter().find_map(|owner| {
                    let declared = *self.field_types.get(&(owner, step.name))?;
                    Some((owner, declared))
                });
                if let Some((owner, declared)) = field {
                    let file = self.symbols[owner as usize].file;
                    return self.held(Written {
                        text: declared.into(),
                        file,
                        scope: Some(owner - self.base[file as usize]),
                        given: self.given_above(part, &given, owner),
                    });
                }
                // `serve.open` names the method.
                let method = self.members(part, step.name).first().copied();
                if let Some(method) =
                    method.filter(|&it| self.symbols[it as usize].kind.is_callable())
                {
                    let owner = self.symbols[method as usize].parent;
                    return Some(Held::Callable(
                        method,
                        self.given_above(part, &given, owner),
                    ));
                }
            }
            let member = self.members(part, step.name).first().copied();
            let result = member.and_then(|it| Some((it, *self.returns.get(&it)?)));
            let Some((member, result)) = result else {
                // `make: () => Row`
                let owner = self.declaring_types(part).into_iter().find_map(|owner| {
                    let declared = *self.field_types.get(&(owner, step.name))?;
                    Some((owner, declared))
                });
                let (owner, declared) = owner.filter(|_| step.call)?;
                let file = self.symbols[owner as usize].file;
                let declared = Written {
                    text: declared.into(),
                    file,
                    scope: Some(owner - self.base[file as usize]),
                    given: self.given_above(part, &given, owner),
                };
                return self.run_type(&declared, step.made);
            };
            let file = self.symbols[member as usize].file;
            if self.returns_receiver(file, result) {
                return Some(match &given {
                    Some(_) => Held::Applied(part, given.clone()),
                    None => Held::Types(types.clone()),
                });
            }
            if result.starts_with(facts::VALUE_PREFIX) {
                return None;
            }
            let given = self.given_above(part, &given, self.symbols[member as usize].parent);
            self.held(Written {
                text: result.into(),
                file,
                scope: Some(member - self.base[file as usize]),
                given: self.call_arguments(member, step.arguments, given, site),
            })
        });
        declared.or_else(|| self.advance_chain(&types, step).ok().map(Held::Types))
    }

    /// What a name or call at the start of an expression gives.
    fn held_head(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        step: Step<'_>,
    ) -> Option<Held<'a>> {
        if step.call {
            let place = reference;
            let local = self.binding(file, place.scope, step.name, place.line, place.byte);
            if let Some(held) =
                local.and_then(|it| self.run_local(file, imports, place, it, step.made))
            {
                return Some(held);
            }
            let call = receiver_call(step.name, reference.scope, reference.line, reference.byte);
            let Outcome::Targets(callees, _) = self.resolve_ref(file, imports, &call) else {
                return None;
            };
            let &(callee, _) = callees.first()?;
            let site = Site {
                file,
                imports,
                reference,
            };
            if self.symbols[callee as usize].kind.is_type() {
                return Some(self.constructed(callee, step.arguments, site));
            }
            let result = *self.returns.get(&callee)?;
            if !self.symbols[callee as usize].kind.is_callable() {
                // `new Row()` of `const Row: Maker<Row>`
                return self.run_held(self.constant_held(callee, result)?, step.made);
            }
            let file = self.symbols[callee as usize].file;
            let scope = Some(callee - self.base[file as usize]);
            if result.starts_with(facts::VALUE_PREFIX) {
                let (types, _) = self.resolve_result_type(file, scope, result)?;
                return Some(Held::Types(types));
            }
            return self.held(Written {
                text: result.into(),
                file,
                scope,
                given: self.call_arguments(callee, step.arguments, None, site),
            });
        }
        if let Some(binding) = self.binding(
            file,
            reference.scope,
            step.name,
            reference.line,
            reference.byte,
        ) {
            return self.held_by_binding(file, imports, reference.scope, binding);
        }
        if let Some((constant, written)) = self.constant_named(file, imports, step.name)
            && let Some(held) = self.constant_held(constant, written)
        {
            return Some(held);
        }
        if let Receiver::Known(types, _) =
            self.receiver_type(file, imports, reference, &[step.name])
        {
            return Some(self.held_types(types));
        }
        let call = receiver_call(step.name, reference.scope, reference.line, reference.byte);
        let Outcome::Targets(callees, _) = self.resolve_ref(file, imports, &call) else {
            return None;
        };
        let &(callee, _) = callees.first()?;
        let symbol = &self.symbols[callee as usize];
        symbol
            .kind
            .is_callable()
            .then_some(Held::Callable(callee, None))
    }

    /// The type of the parameter `position` of a function, or of an interface that is called.
    fn declared_parameter(&self, held: &Held<'a>, position: usize) -> Option<Held<'a>> {
        let (class, given) = match held {
            Held::Callable(callee, given) => {
                let file = self.symbols[*callee as usize].file;
                let scope = Some(*callee - self.base[file as usize]);
                let text = self.typescript_parameter(*callee, position)?;
                return self.held(Written {
                    text: text.into(),
                    file,
                    scope,
                    given: given.clone(),
                });
            }
            Held::Types(types) => {
                let class = *types.first()?;
                (class, self.default_arguments(class, Vec::new()))
            }
            Held::Applied(class, given) => (*class, given.clone()),
            _ => return None,
        };
        let file = self.symbols[class as usize].file;
        // The first signature whose parameter is known decides.
        facts::CALL_SIGNATURES.iter().find_map(|name| {
            let written = *self.field_types.get(&(class, *name))?;
            let (parameters, _) = typescript_text::function_type(written)?;
            let text = super::typescript_function_parameter(parameters, position)?;
            self.held(Written {
                text: text.into(),
                file,
                scope: Some(class - self.base[file as usize]),
                given: given.clone(),
            })
        })
    }

    fn held_by_binding(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &'a Binding,
    ) -> Option<Held<'a>> {
        let type_name: &'a str = &binding.type_name;
        if type_name.starts_with(facts::FULL_TYPE_PREFIX)
            || type_name.starts_with(facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX)
        {
            return self.held(Written {
                text: type_name.into(),
                file,
                scope,
                given: None,
            });
        }
        if binding.declared && typescript_text::plain_name(type_name).is_some() {
            let _guard = DepthGuard::enter()?;
            let bound = self.written_bound(file, scope, type_name);
            if let Some(bound) = bound.filter(|bound| bound.starts_with('{')) {
                return self.held(Written {
                    text: bound.to_owned().into(),
                    file,
                    scope,
                    given: None,
                });
            }
        }
        if let Some((types, _)) = self.bound_type(file, imports, scope, binding).flatten() {
            // `const s = signal(row)` is more than a `Signal`.
            if let &[class] = types.as_slice()
                && let signature = &self.symbols[class as usize].signature
                && typescript_text::declared_parameters(signature).is_some()
                && let Some(held @ Held::Applied(..)) =
                    self.held_by_value(file, imports, scope, binding)
            {
                return Some(held);
            }
            return Some(self.held_types(types));
        }
        self.held_by_value(file, imports, scope, binding)
    }

    /// The value of a constant of a module recorded as `written`.
    fn constant_held(&self, constant: u32, written: &str) -> Option<Held<'a>> {
        let symbol = &self.symbols[constant as usize];
        let (file, local) = (symbol.file, constant - self.base[symbol.file as usize]);
        if written.starts_with(facts::FULL_TYPE_PREFIX) {
            return self.held(Written {
                text: written.to_owned().into(),
                file,
                scope: Some(local),
                given: None,
            });
        }
        let _guard = DepthGuard::enter()?;
        // `{ ...rows, extra: make }`, `predicate(Row)`
        let named =
            |binding: &&Binding| binding.scope == Some(local) && *binding.name == *symbol.name;
        let own = self.facts(file)?.bindings.iter().rfind(named);
        let imports = self.file_imports.get(file as usize)?;
        own.and_then(|own| self.held_by_value(file, imports, Some(local), own))
            .or_else(|| {
                let (types, _) = self.resolve_result_type(file, Some(local), written)?;
                Some(self.held_types(types))
            })
    }

    /// What a call of a local name gives that holds a function or a class.
    fn run_local(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        binding: &'a Binding,
        made: bool,
    ) -> Option<Held<'a>> {
        let type_name: &'a str = &binding.type_name;
        if type_name.starts_with(facts::TYPEOF_PREFIX) {
            let held = self.held_by_binding(file, imports, reference.scope, binding)?;
            return self.run_held(held, made);
        }
        let declared = Written {
            text: type_name.into(),
            file,
            scope: reference.scope,
            given: None,
        };
        self.run_type(&declared, made)
    }

    /// What a call of a value of the type `(id: number) => Row`, `new () => Row` or an alias of one
    /// gives; `made` where the call stands behind `new`.
    fn run_type(&self, written: &Written<'a>, made: bool) -> Option<Held<'a>> {
        let _guard = DepthGuard::enter()?;
        self.run_held(self.held(written.clone())?, made)
    }

    fn run_held(&self, held: Held<'a>, made: bool) -> Option<Held<'a>> {
        match held {
            Held::Function(function) if !made => {
                let (_, result) = typescript_text::function_type(&function.text)?;
                self.held(function.with(result))
            }
            Held::Code(code) if !made => {
                let reference = receiver_call("", code.scope, code.line, code.byte);
                let imports = self.file_imports.get(code.file as usize)?;
                let value = code.text.strip_prefix("=>")?;
                self.held_expression(code.file, imports, &reference, value)
            }
            Held::Maker(object) if made => Some(*object),
            // `interface Type<T> { new (): T }`
            Held::Types(types) if made => self.constructs(*types.first()?, None),
            Held::Applied(class, given) if made => self.constructs(class, given),
            _ => None,
        }
    }

    fn constructs(&self, class: u32, given: Given) -> Option<Held<'a>> {
        let result = *self.field_types.get(&(class, facts::CONSTRUCT_SIGNATURE))?;
        let file = self.symbols[class as usize].file;
        self.held(Written {
            text: result.into(),
            file,
            scope: Some(class - self.base[file as usize]),
            given,
        })
    }

    /// The type that a constant of the type `(x: any) => x is Row` proves.
    pub(super) fn proven_by(&self, constant: u32, asserted: bool) -> Option<Ids> {
        let (_, written) = self.constant_among(&[constant])?;
        let Held::Function(function) = self.constant_held(constant, written)? else {
            return None;
        };
        let (_, result) = typescript_text::function_type(&function.text)?;
        let (asserts, result) = match result.strip_prefix("asserts ") {
            Some(result) => (true, result),
            None => (false, result),
        };
        let (_, declared) = result.split_once(" is ")?;
        (asserts == asserted)
            .then(|| self.held(function.with(declared)))??
            .types()
    }

    /// The member `name` of an object literal.
    fn code_member(&self, code: &Code, name: &str) -> Option<Held<'a>> {
        let value = self.code_value(code, name)?;
        let reference = receiver_call("", code.scope, code.line, code.byte);
        let imports = self.file_imports.get(code.file as usize)?;
        self.held_expression(code.file, imports, &reference, &value)
    }

    /// The value of the member `name` as written; the last one counts.
    fn code_value(&self, code: &Code, name: &str) -> Option<String> {
        let _guard = DepthGuard::enter()?;
        let members = code.text.strip_prefix('{')?.strip_suffix('}')?;
        let members = typescript_text::split(members, b',');
        members.into_iter().rev().find_map(|member| {
            if let Some(object) = member.strip_prefix("...") {
                let path = format!("{object}.{name}");
                let call = receiver_call(&path, code.scope, code.line, code.byte);
                let imports = self.file_imports.get(code.file as usize)?;
                let outcome = self.resolve_ref(code.file, imports, &call);
                let own = matches!(outcome, Outcome::Targets(_, Confidence::Exact));
                return own.then_some(path);
            }
            let value = member.strip_prefix(name)?.strip_prefix(':')?;
            Some(value.to_owned())
        })
    }

    /// What `all.row()` runs under `const all = { row: makeRow, ...rows }`.
    fn literal_target(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        object: &str,
    ) -> Option<Outcome> {
        let object = Step::field(object);
        let Held::Code(code) = self.held_head(file, imports, reference, object)? else {
            return None;
        };
        let path = self.code_value(&code, &reference.name)?;
        typescript_text::plain_name(&path).filter(|name| *name == path)?;
        let call = receiver_call(&path, code.scope, code.line, code.byte);
        let imports = self.file_imports.get(code.file as usize)?;
        match self.resolve_ref(code.file, imports, &call) {
            Outcome::Targets(targets, _) => {
                let same = |&(target, _): &(u32, _)| (target, Confidence::Inferred);
                let targets = targets.iter().map(same).collect();
                Some(Outcome::Targets(targets, Confidence::Inferred))
            }
            _ => None,
        }
    }

    /// What the expression behind a binding without a declared type gives.
    fn held_by_value(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<Held<'a>> {
        let follow = || self.followed_value(file, imports, scope, binding);
        let index = self
            .facts(file)
            .and_then(|facts| facts.bindings.element_offset(binding));
        match index {
            Some(index) if super::RESOLVING.get() => super::known::remembered(
                &BOUND_VALUES,
                (file, index, scope),
                || None,
                || follow().map(Held::kept),
            ),
            _ => follow(),
        }
    }

    fn followed_value(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<Held<'a>> {
        let type_name: &str = &binding.type_name;
        let reference = receiver_call("", scope, binding.line, binding.value_byte);
        if let Some(collection) = type_name.strip_prefix("range:") {
            let held = self.held_expression(file, imports, &reference, collection)?;
            let item = Step {
                name: facts::STEP_ITEM,
                ..Step::default()
            };
            let site = Site {
                file,
                imports,
                reference: &reference,
            };
            return self.held_step(held, item, site);
        }
        if let Some(expression) = type_name.strip_prefix(facts::TYPEOF_PREFIX) {
            return self.held_expression(file, imports, &reference, expression);
        }
        // `rows.map((list) => list.forEach(..))`: the parameter of a callback.
        if let Some((callee, marker)) = type_name
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)
            .and_then(|chain| chain.rsplit_once(",#arg0x"))
        {
            let position = marker.split('=').next()?.parse().ok()?;
            let reference = receiver_call("", scope, binding.line, binding.value_byte);
            return self.visited_by(file, imports, &reference, callee, position);
        }
        let call = type_name.strip_prefix("await:").unwrap_or(type_name);
        chains::call_binding(call)?;
        // `pick(rows)`, kept with its arguments
        let written = call
            .split_once(facts::ARGUMENTS_MARK)
            .and_then(|(callee, told)| {
                let told = told.trim_end_matches('?').strip_suffix("()")?;
                Some(Cow::Owned(format!("{callee}{told}")))
            });
        let call = written.unwrap_or(Cow::Borrowed(call));
        self.held_expression(file, imports, &reference, &call)
    }

    fn held_expression(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        expression: &str,
    ) -> Option<Held<'a>> {
        let _guard = DepthGuard::enter()?;
        let expression = expression.trim();
        // `{row:make()}`, `=>make()`
        if expression.starts_with("=>") || expression.starts_with('{') && expression.ends_with('}')
        {
            return Some(Held::Code(Code {
                text: expression.into(),
                file,
                scope: reference.scope,
                line: reference.line,
                byte: reference.byte,
            }));
        }
        // `stores.get(id) || fallback`: every alternative counts.
        let alternatives = typescript_text::alternatives(expression);
        if alternatives != [expression] {
            let mut types = Ids::new();
            for alternative in alternatives {
                let held = self.held_expression(file, imports, reference, alternative)?;
                types.extend(held.types()?);
            }
            types.sort_unstable();
            types.dedup();
            return Some(Held::Types(types));
        }
        // `let disk; .. disk = host.pick()`: `host` means what it means at the assignment.
        if let Some(assigned) = expression.strip_prefix(facts::ASSIGNED_PREFIX) {
            let (place, value) = assigned.split_once(' ')?;
            let (byte, line) = place.split_once('.')?;
            let (byte, line) = (byte.parse().ok()?, line.parse().ok()?);
            let reference = receiver_call("", reference.scope, line, byte);
            return self.held_expression(file, imports, &reference, value);
        }
        let site = Site {
            file,
            imports,
            reference,
        };
        // `[load(), make()][0].run()`, `[...rows]`
        if expression.starts_with('[')
            && let Some(close) = chains::closing(expression.as_bytes(), 0, b'[', b']')
        {
            let parts = typescript_text::split(&expression[1..close], b',');
            let spread = parts.iter().any(|part| part.starts_with("..."));
            let parts: Vec<Option<Held<'a>>> = parts
                .into_iter()
                .map(|part| match part.strip_prefix("...") {
                    Some(list) => {
                        self.element(&self.held_expression(file, imports, reference, list)?)
                    }
                    None => self.held_expression(file, imports, reference, part),
                })
                .collect();
            let mut held = Held::Parts(parts);
            if spread {
                held = Held::List(Box::new(self.element(&held)?));
            }
            let chain = format!("head{}", &expression[close + 1..]);
            for step in chains::indexed_steps(&chain)?.into_iter().skip(1) {
                held = self.held_step(held, step, site)?;
            }
            return Some(held);
        }
        if expression.starts_with('(')
            && let Some(close) = chains::closing(expression.as_bytes(), 0, b'(', b')')
        {
            let inner = &expression[1..close];
            let head = if let Some(at) = typescript_text::cast(inner) {
                // `(this.store as Disk).open()`: the cast names the type.
                let (text, scope) = (inner[at..].to_owned().into(), reference.scope);
                let given = None;
                Some(self.held(Written {
                    text,
                    file,
                    scope,
                    given,
                })?)
            } else if typescript_text::alternatives(inner) != [inner] {
                // `(small ? disk : tape).open()`
                Some(self.held_expression(file, imports, reference, inner)?)
            } else {
                None
            };
            if let Some(mut held) = head {
                // The bracket stands for the head of the chain.
                let chain = format!("head{}", &expression[close + 1..]);
                for step in chains::indexed_steps(&chain)?.into_iter().skip(1) {
                    held = self.held_step(held, step, site)?;
                }
                return Some(held);
            }
        }
        let mut steps = chains::indexed_steps(expression)?;
        if expression.starts_with("new ")
            && let Some(call) = steps.iter_mut().find(|step| step.call)
        {
            call.made = true;
        }
        // `Object.values(this.stores)`
        let listed = LISTED.iter().find(|(function, _)| {
            expression
                .strip_prefix(function)
                .is_some_and(|rest| rest.starts_with('('))
        });
        let (mut held, rest) = if let Some((function, method)) = listed
            && self
                .binding(
                    file,
                    reference.scope,
                    function.split_once('.')?.0,
                    reference.line,
                    reference.byte,
                )
                .is_none()
        {
            let close = chains::closing(expression.as_bytes(), function.len(), b'(', b')')?;
            let inner = &expression[function.len() + 1..close];
            (self.listed(inner, method, site)?, steps.get(2..)?)
        } else {
            self.held_start(&steps, site)?
        };
        for step in rest {
            held = self.held_step(held, *step, site)?;
        }
        Some(held)
    }

    /// What the first of the `steps` gives, or the first ones together where a module stands in
    /// front: `api.rows()`.
    fn held_start<'s, 't>(
        &self,
        steps: &'s [Step<'t>],
        site: Site<'_>,
    ) -> Option<(Held<'a>, &'s [Step<'t>])> {
        const MODULES: usize = 3;
        let (first, rest) = steps.split_first()?;
        let Site {
            file,
            imports,
            reference,
        } = site;
        let imported = imports.names.get(first.name);
        // `expect(row).toBe()` of a package outside
        if matches!(imported, Some(super::Target::External(_)))
            && self
                .binding(
                    file,
                    reference.scope,
                    first.name,
                    reference.line,
                    reference.byte,
                )
                .is_none()
        {
            return None;
        }
        if let Some(held) = self.held_head(file, imports, reference, *first) {
            return Some((held, rest));
        }
        imported?;
        let mut path = first.name.to_owned();
        for at in 1..steps.len().min(MODULES + 1) {
            if steps[at - 1].call || steps[at].name.starts_with('#') {
                return None;
            }
            path = format!("{path}.{}", steps[at].name);
            if steps[at].call {
                let call = Step {
                    name: &path,
                    ..steps[at]
                };
                let held = self.held_head(file, imports, reference, call)?;
                return Some((held, &steps[at + 1..]));
            }
            // `api.Row.init()` of `export const Row: Maker<Row>`
            let named = receiver_call(&path, reference.scope, reference.line, reference.byte);
            // `api.serve({ open(row) {} })`: the function that is called.
            let taken = steps.get(at + 1);
            if taken.is_some_and(|step| step.name.starts_with(facts::STEP_PARAMETER))
                && let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &named)
                && let Some(&(callee, _)) = targets.first()
                && self.symbols[callee as usize].kind.is_callable()
            {
                return Some((Held::Callable(callee, None), &steps[at + 1..]));
            }
            let named = Ref {
                kind: facts::RefKind::Value,
                ..named
            };
            if let Outcome::Targets(targets, Confidence::Exact) =
                self.resolve_ref(file, imports, &named)
            {
                let symbols: Ids = targets.iter().map(|&(target, _)| target).collect();
                let constant = self.constant_among(&symbols);
                if let Some(held) = constant.and_then(|it| self.constant_held(it.0, it.1)) {
                    return Some((held, &steps[at + 1..]));
                }
            }
        }
        None
    }

    /// What `Object.values(inner)` gives; every promise that `Promise.all` waits for is known by
    /// its value already, so the list stays what it is.
    fn listed(&self, inner: &str, method: &str, site: Site<'_>) -> Option<Held<'a>> {
        let held = self.held_expression(site.file, site.imports, site.reference, inner)?;
        if method == WAITED {
            return Some(held);
        }
        let list = Step {
            name: method,
            call: true,
            ..Step::default()
        };
        self.held_step(held, list, site)
    }

    fn holds_containers(&self, file: u32) -> bool {
        self.file_type(file) != Some(crate::domain::filetype::FileType::JavaScript)
            && self.is_ecmascript(file)
    }

    /// Types of a variable whose value comes out of a container; exact for the one type that a
    /// declared container gives a loop.
    pub(super) fn contained_binding(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<(Ids, Confidence)> {
        if !self.holds_containers(file) {
            return None;
        }
        let types = self.held_by_value(file, imports, scope, binding)?.types()?;
        let declared = types.len() == 1
            && binding
                .type_name
                .strip_prefix("range:")
                .and_then(|list| self.binding(file, scope, list, binding.line, binding.value_byte))
                .is_some_and(|list| {
                    list.declared && list.type_name.starts_with(facts::FULL_TYPE_PREFIX)
                });
        let confidence = if declared {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        Some((types, confidence))
    }

    /// Members `name` of a receiver that comes out of a container.
    pub(super) fn contained_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> Option<Outcome> {
        if !self.holds_containers(file) {
            return None;
        }
        // One call is asked twice: before a guess by its name and where nothing was found.
        let mut place = crate::domain::hash::FxHasher::default();
        let name = reference.name.as_str();
        (file, reference.byte, name, qualifier).hash(&mut place);
        let asked = place.finish();
        if reference.byte != facts::NO_BYTE && UNKNOWN.get() == asked {
            return None;
        }
        let found = self.held_member(file, imports, reference, qualifier);
        if found.is_none() {
            UNKNOWN.set(asked);
        }
        found
    }

    fn held_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> Option<Outcome> {
        let read = reference.kind == facts::RefKind::Value;
        let mut constant = None;
        if !qualifier.contains(['.', '[', '(']) {
            constant = self.constant_named(file, imports, qualifier);
            if (constant.is_some() || self.is_object_literal(file, reference, qualifier))
                && let Some(found) = self.literal_target(file, imports, reference, qualifier)
            {
                return Some(found);
            }
            // `Row.init()` of `const Row: Maker<Row>`, beside a type of that name
            let typed = |it: &(u32, &str)| it.1.starts_with(facts::FULL_TYPE_PREFIX);
            if !read && !constant.as_ref().is_some_and(typed) {
                return None;
            }
        }
        // `(input as string).endsWith()`
        if typescript_text::cast(qualifier.trim_start_matches('('))
            .and_then(|at| qualifier.trim_start_matches('(')[at..].split_once(')'))
            .is_some_and(|(declared, rest)| rest.is_empty() && PRIMITIVES.contains(&declared))
        {
            return Some(Outcome::External);
        }
        // `all.kinds.load()` of `const all = { kinds }`
        if self.is_object_literal(file, reference, qualifier)
            && let Some(found) = self.literal_path(file, imports, reference, qualifier)
        {
            return Some(found);
        }
        let held = self.held_expression(file, imports, reference, qualifier)?;
        let object = matches!(held, Held::Code(_) | Held::Maker(_));
        let Some(types) = held.types() else {
            // A list, a map or a function has only the members of the standard library.
            return (!object && !read).then_some(Outcome::External);
        };
        let found = self.chain_targets(&types, &reference.name);
        // `issue: (text: string) => void` runs what nobody knows, and no method of that name.
        let named = |&owner: &u32| {
            let declaring = self.declaring_types(owner);
            let name = reference.name.as_str();
            declaring
                .iter()
                .any(|&owner| self.field_types.contains_key(&(owner, name)))
        };
        if found.is_none() && !read && types.iter().any(named) {
            return Some(Outcome::External);
        }
        let exact = constant.is_some()
            && matches!(&found, Some(Outcome::Targets(targets, _)) if targets.len() == 1);
        match found {
            // The constant states its type.
            Some(Outcome::Targets(targets, _)) if exact => {
                let same = |&(target, _): &(u32, _)| (target, Confidence::Exact);
                Some(Outcome::Targets(
                    targets.iter().map(same).collect(),
                    Confidence::Exact,
                ))
            }
            found => found,
        }
    }

    /// The same through names alone: `all.kinds.load()` is `kinds.load()`.
    fn literal_path(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &str,
    ) -> Option<Outcome> {
        let (object, rest) = path.split_once('.')?;
        let (key, rest) = rest
            .split_once('.')
            .map_or((rest, ""), |(key, rest)| (key, rest));
        let object = Step::field(object);
        let Held::Code(code) = self.held_head(file, imports, reference, object)? else {
            return None;
        };
        let mut path = self.code_value(&code, key)?;
        if !rest.is_empty() {
            path = format!("{path}.{rest}");
        }
        let path = format!("{path}.{}", reference.name);
        typescript_text::plain_name(&path).filter(|name| *name == path)?;
        let call = receiver_call(&path, code.scope, code.line, code.byte);
        let imports = self.file_imports.get(code.file as usize)?;
        match self.resolve_ref(code.file, imports, &call) {
            found @ Outcome::Targets(_, Confidence::Exact) => Some(found),
            _ => None,
        }
    }

    /// Whether the name at the start of `make.row()` holds `{ row() { .. } }`.
    pub(super) fn is_object_literal(&self, file: u32, reference: &Ref, qualifier: &str) -> bool {
        let head = qualifier.split(['.', '(', '[']).next().unwrap_or_default();
        self.holds_containers(file)
            && self
                .binding(file, reference.scope, head, reference.line, reference.byte)
                .and_then(|binding| binding.type_name.strip_prefix(facts::TYPEOF_PREFIX))
                .and_then(|value| value.strip_prefix(facts::ASSIGNED_PREFIX)?.split_once(' '))
                .is_some_and(|(_, value)| value.starts_with('{'))
    }

    /// Types of `fields` read one after the other from `owner`, whose first field is a container.
    pub(super) fn held_fields(&self, owner: u32, fields: &[&str]) -> Option<Ids> {
        let recorded = *self.field_types.get(&(owner, *fields.first()?))?;
        let container = recorded.strip_prefix(facts::FULL_TYPE_PREFIX)?;
        typescript_text::container(container)?;
        let mut held = Held::Types(smallvec::smallvec![owner]);
        let file = self.symbols[owner as usize].file;
        let site = Site {
            file,
            imports: self.file_imports.get(file as usize)?,
            reference: &receiver_call("", None, 0, facts::NO_BYTE),
        };
        for name in fields {
            held = self.held_step(held, Step::field(name), site)?;
        }
        held.types()
    }

    /// Type of the parameter `position` of a callback that a container calls with its parts.
    pub(super) fn contained_parameter(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        callee: &str,
        position: usize,
    ) -> Option<Ids> {
        if !self.holds_containers(file) {
            return None;
        }
        self.visited_by(file, imports, reference, callee, position)?
            .types()
    }

    fn visited_by(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        callee: &str,
        position: usize,
    ) -> Option<Held<'a>> {
        let steps = chains::tagged_steps(callee)?;
        let (method, receiver) = steps.split_last()?;
        let site = Site {
            file,
            imports,
            reference,
        };
        let (mut held, rest) = match receiver {
            [object, function, rest @ ..] if !function.callback.is_empty() => {
                let listed = LISTED
                    .iter()
                    .find(|(path, _)| path.split_once('.') == Some((object.name, function.name)));
                match listed {
                    Some((_, method)) => (self.listed(function.callback, method, site)?, rest),
                    None => (
                        self.held_head(file, imports, reference, *object)?,
                        &receiver[1..],
                    ),
                }
            }
            _ => {
                let (first, rest) = receiver.split_first()?;
                (self.held_head(file, imports, reference, *first)?, rest)
            }
        };
        for step in rest {
            held = self.held_step(held, *step, site)?;
        }
        self.visited(&held, method.name, position)
    }

    /// What the type parameter `wanted` of `callee` is in `mapValue(stores, (store) => ..)` under
    /// `mapValue<T>(of: Record<string, T>, run: (value: T) => void)`, where `argument` is `stores`.
    pub(super) fn inferred_argument(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        callee: u32,
        wanted: &str,
        argument: &str,
    ) -> Option<Ids> {
        let symbol = &self.symbols[callee as usize];
        let (head, list) = symbol.signature.split_once('<')?;
        let (names, end) = typescript_text::type_parameter_names(list)?;
        if head.contains('(') || !names.contains(&wanted) || !self.holds_containers(file) {
            return None;
        }
        let declared = super::typescript_function_parameter(&list[end + 1..], 0)?;
        let given = self.held_expression(file, imports, reference, argument)?;
        let mut found = vec![None; names.len()];
        let home = Written {
            text: declared.into(),
            file: symbol.file,
            scope: Some(callee - self.base[symbol.file as usize]),
            given: None,
        };
        self.infer(&home, given, &names, &mut found);
        let at = names.iter().position(|name| *name == wanted)?;
        found.swap_remove(at)?.types()
    }

    /// Types of a type recorded with its arguments when they are not those of its name: none for a
    /// standard container, whose members are not those of its parts, and `Store` for
    /// `Maybe<Store>`.
    pub(super) fn kept_type(&self, file: u32, scope: Option<u32>, recorded: &str) -> Option<Ids> {
        if !self.is_ecmascript(file) {
            return None;
        }
        // `Box<Row>` is found by its own name.
        let class = recorded
            .strip_prefix(facts::FULL_TYPE_PREFIX)
            .filter(|text| text.ends_with('>') && computed(text).is_none())
            .and_then(typescript_text::plain_name)
            .and_then(|name| self.resolve_type(file, None, scope, name));
        if let Some((types, _)) = class
            && let &[class] = types.as_slice()
            && self.symbols[class as usize].kind != SymKind::Alias
            && self.index_signature(class).is_none()
        {
            return None;
        }
        let held = self.held(Written {
            text: recorded.to_owned().into(),
            file,
            scope,
            given: None,
        });
        let text = recorded.strip_prefix(facts::FULL_TYPE_PREFIX)?;
        // The name in front of `Page['rows']` and `typeof Page` is not the type of the value.
        let indexed = typescript_text::indexed_access(text);
        if indexed.is_some()
            || typescript_text::made(text).is_some()
            || typescript_text::function_type(text).is_some()
        {
            let held = held.and_then(Held::types).or_else(|| {
                // `Dns["Service"]`, whose member a package outside declares, is named after it.
                let (owner, member) = indexed?;
                let (types, _) = self.resolve_type(file, None, scope, owner)?;
                let known = types.iter().any(|&owner| {
                    let declaring = self.declaring_types(owner);
                    declaring
                        .iter()
                        .any(|&owner| self.field_names.contains(&(owner, member)))
                        || !self.members(owner, member).is_empty()
                });
                (!known).then_some(types)
            });
            return Some(held.unwrap_or_default());
        }
        match held? {
            Held::Applied(..) => None,
            Held::Types(types) => (typescript_text::unwrapped_utility(text).is_some()
                || computed(text).is_some()
                || typescript_text::intersected(text).len() > 1
                || typescript_text::plain_name(text)
                    .and_then(|name| self.resolve_type(file, None, scope, name))
                    .is_some_and(|(named, _)| {
                        let alias =
                            |&named: &u32| self.symbols[named as usize].kind == SymKind::Alias;
                        named != types && named.iter().all(alias)
                    }))
            .then_some(types),
            _ => Some(Ids::new()),
        }
    }
}
