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

/// A type as written in a file.
#[derive(Clone)]
struct Written<'a> {
    text: Cow<'a, str>,
    file: u32,
    scope: Option<u32>,
}

/// What an expression has reached.
#[derive(Clone)]
enum Held<'a> {
    Types(Ids),
    Container(Written<'a>),
    /// A list whose element no type names: `rows.map((row) => row.next())`.
    List(Box<Held<'a>>),
    /// `[load(), 1]`; the parts of which nothing is known are `None`.
    Parts(Vec<Option<Held<'a>>>),
}

impl Held<'_> {
    /// The same without a loan, so that it can be remembered.
    fn kept(self) -> Held<'static> {
        match self {
            Held::Types(types) => Held::Types(types),
            Held::Container(Written { text, file, scope }) => {
                let text = Cow::Owned(text.into_owned());
                Held::Container(Written { text, file, scope })
            }
            Held::List(element) => Held::List(Box::new(element.kept())),
            Held::Parts(parts) => {
                Held::Parts(parts.into_iter().map(|part| part.map(Held::kept)).collect())
            }
        }
    }
}

thread_local! {
    /// What the values of variables of the file in work give; each is followed once.
    static BOUND_VALUES: std::cell::RefCell<
        super::known::Known<super::AskedBinding, Option<Held<'static>>>,
    > = std::cell::RefCell::default();
}

/// Forgets the values of the previous file.
pub(super) fn forget_values() {
    super::known::clear(&BOUND_VALUES);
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
        Held::Types(_) => false,
        Held::List(_) | Held::Parts(_) => true,
        Held::Container(list) => {
            matches!(
                typescript_text::container(&list.text),
                Some(Container::List(_))
            )
        }
    }
}

/// Whether a callback of the list method takes one element after the other.
fn visits(method: &str) -> bool {
    matches!(
        method,
        "forEach"
            | "map"
            | "filter"
            | "some"
            | "every"
            | "find"
            | "findIndex"
            | "findLast"
            | "findLastIndex"
            | "flatMap"
    )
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
                typescript_text::member_type(object, name)?.to_owned()
            }
            _ => return None,
        },
    )
}

/// The part a callback of `method` receives as parameter `position`.
fn received<'t>(text: &'t str, method: &str, position: usize) -> Option<&'t str> {
    match (typescript_text::container(text)?, method, position) {
        (Container::List(element), method, 0) if visits(method) => Some(element),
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
        let Written { text, file, scope } = written;
        let text = match text.strip_prefix(facts::FULL_TYPE_PREFIX) {
            Some(full) => Cow::Owned(full.to_owned()),
            None => text,
        };
        if let Some(inner) = typescript_text::unwrapped_utility(&text) {
            let text = inner.to_owned().into();
            return self.held(Written { text, file, scope });
        }
        if let Some((name, inner)) = computed(&text) {
            let _guard = DepthGuard::enter()?;
            if name != "ReturnType" {
                let text = inner.to_owned().into();
                return self.held(Written { text, file, scope });
            }
            let function = inner.strip_prefix("typeof ")?;
            let reference = receiver_call("", scope, u32::MAX, facts::NO_BYTE);
            let imports = self.file_imports.get(file as usize)?;
            return self.held_expression(file, imports, &reference, &format!("{function}()"));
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
            return (!shadowed).then_some(Held::Container(Written { text, file, scope }));
        }
        if let Some(text) = self.applied_alias(file, scope, &text) {
            let _guard = DepthGuard::enter()?;
            let text = text.into();
            return self.held(Written { text, file, scope });
        }
        if let Some(text) = self.applied_index(file, scope, &text) {
            let text = text.into();
            return Some(Held::Container(Written { text, file, scope }));
        }
        let arms = text
            .strip_prefix(facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX)
            .unwrap_or(&text);
        let mut types = Ids::new();
        for arm in typescript_text::arms(arms) {
            // `string | Store`: only the store has members of the project.
            if PRIMITIVES.contains(&arm) {
                continue;
            }
            let name = typescript_text::plain_name(arm)?;
            types.extend(self.resolve_type(file, None, scope, name)?.0);
        }
        types.sort_unstable();
        types.dedup();
        (!types.is_empty()).then(|| self.held_types(types))
    }

    /// What `Maybe<Store>` stands for when an alias of its arguments has that name.
    fn applied_alias(&self, file: u32, scope: Option<u32>, text: &str) -> Option<String> {
        let name = typescript_text::plain_name(text).filter(|_| text.ends_with('>'))?;
        let (types, _) = self.resolve_type(file, None, scope, name)?;
        let &[alias] = types.as_slice() else {
            return None;
        };
        let alias = &self.symbols[alias as usize];
        (alias.kind == SymKind::Alias)
            .then(|| typescript_text::applied_alias(&alias.signature, text))
            .flatten()
    }

    /// `Record<string, Disk>` for `Stores<Disk>` under `interface Stores<T> { [name: string]: T }`.
    fn applied_index(&self, file: u32, scope: Option<u32>, text: &str) -> Option<String> {
        let name = typescript_text::plain_name(text).filter(|_| text.ends_with('>'))?;
        let (types, _) = self.resolve_type(file, None, scope, name)?;
        let &[owner] = types.as_slice() else {
            return None;
        };
        let value = self.index_signature(owner)?;
        let declaration = &self.symbols[owner as usize].signature;
        let value = typescript_text::applied(declaration, value, text)?;
        Some(format!("Record<string, {value}>"))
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

    /// Types, or the container that `type Stores = Map<string, Store>` names.
    fn held_types(&self, types: Ids) -> Held<'a> {
        if let &[alias] = types.as_slice()
            && self.symbols[alias as usize].kind == SymKind::Alias
            && let Some(text) =
                typescript_text::alias_value(&self.symbols[alias as usize].signature)
        {
            let file = self.symbols[alias as usize].file;
            let scope = Some(alias - self.base[file as usize]);
            let held = match typescript_text::container(text) {
                Some(_) => Some(text.to_owned()),
                None => self.applied_index(file, scope, text),
            };
            if let Some(text) = held {
                let text = text.into();
                return Held::Container(Written { text, file, scope });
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
            });
        }
        Held::Types(types)
    }

    /// The constraint of the type parameter `name` around a place: `Row` for `T extends Row`.
    /// `Some(None)` where it says nothing; `None` where no such parameter hides the types.
    pub(super) fn typescript_bound(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
    ) -> Option<Option<Ids>> {
        let facts = self.facts(file)?;
        let bound = super::scope_chain(facts, scope).find_map(|local| {
            let symbol = self
                .symbols
                .get((self.base[file as usize] + local) as usize)?;
            if !symbol.signature.contains('<') {
                return None;
            }
            typescript_text::type_parameter_bound(&symbol.signature, name)
        })?;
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
                        Held::Types(types) => all.extend_from_slice(types),
                        part => return (parts.len() == 1).then(|| part.clone()),
                    }
                }
                all.sort_unstable();
                all.dedup();
                (!all.is_empty()).then_some(Held::Types(all))
            }
            Held::Container(Written { text, file, scope }) => {
                let text = received(text, "forEach", 0)?.to_owned().into();
                let (file, scope) = (*file, *scope);
                self.held(Written { text, file, scope })
            }
            Held::Types(_) => None,
        }
    }

    /// What the parameter `position` of a callback that `method` of `held` calls is.
    fn visited(&self, held: &Held<'a>, method: &str, position: usize) -> Option<Held<'a>> {
        match held {
            Held::Container(Written { text, file, scope }) if method != "then" => {
                let text = received(text, method, position)?.to_owned().into();
                let (file, scope) = (*file, *scope);
                self.held(Written { text, file, scope })
            }
            Held::List(_) | Held::Parts(_) if method != "then" => {
                (visits(method) && position == 0).then(|| self.element(held))?
            }
            // The value of a promise; a type of the project may have a `then` of its own.
            Held::Types(types) => (method == "then"
                && position == 0
                && types
                    .iter()
                    .all(|&part| self.members(part, method).is_empty()))
            .then(|| held.clone()),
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
        let types = match held {
            Held::Types(types) => types,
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
                    (name, false) if name.starts_with(facts::STEP_TUPLE_PART) => {
                        self.element(&held)
                    }
                    _ => None,
                };
            }
            Held::Container(Written { text, file, scope }) => {
                let text = part(&text, step)?.into();
                return self.held(Written { text, file, scope });
            }
        };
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
                    });
                }
            }
            let member = *self.members(part, step.name).first()?;
            let result = *self.returns.get(&member)?;
            let file = self.symbols[member as usize].file;
            if self.returns_receiver(file, result) || result.starts_with(facts::VALUE_PREFIX) {
                return None;
            }
            self.held(Written {
                text: result.into(),
                file,
                scope: Some(member - self.base[file as usize]),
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
            let call = receiver_call(step.name, reference.scope, reference.line, reference.byte);
            let Outcome::Targets(callees, _) = self.resolve_ref(file, imports, &call) else {
                return None;
            };
            let &(callee, _) = callees.first()?;
            if self.symbols[callee as usize].kind.is_type() {
                return Some(Held::Types(smallvec::smallvec![callee]));
            }
            let result = *self.returns.get(&callee)?;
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
        if let Some((constant, written)) = self.written_constant(file, imports, step.name) {
            let file = self.symbols[constant as usize].file;
            return self.held(Written {
                text: written.to_owned().into(),
                file,
                scope: Some(constant - self.base[file as usize]),
            });
        }
        match self.receiver_type(file, imports, reference, &[step.name]) {
            Receiver::Known(types, _) => Some(self.held_types(types)),
            _ => None,
        }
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
            });
        }
        if let Some((types, _)) = self.bound_type(file, imports, scope, binding).flatten() {
            return Some(self.held_types(types));
        }
        self.held_by_value(file, imports, scope, binding)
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
                call: false,
                tries: 0,
                callback: "",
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
        self.held_expression(file, imports, &reference, call)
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
        // `stores.get(id) || fallback`: every alternative counts.
        let alternatives = typescript_text::alternatives(expression);
        if alternatives != [expression] {
            let mut types = Ids::new();
            for alternative in alternatives {
                match self.held_expression(file, imports, reference, alternative)? {
                    Held::Types(found) => types.extend(found),
                    _ => return None,
                }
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
                Some(self.held(Written { text, file, scope })?)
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
        let steps = chains::indexed_steps(expression)?;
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
            let (first, rest) = steps.split_first()?;
            (self.held_head(file, imports, reference, *first)?, rest)
        };
        for step in rest {
            held = self.held_step(held, *step, site)?;
        }
        Some(held)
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
            tries: 0,
            callback: "",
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
        let Held::Types(types) = self.held_by_value(file, imports, scope, binding)? else {
            return None;
        };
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
        let read = reference.kind == facts::RefKind::Value;
        if !self.holds_containers(file) || !read && !qualifier.contains(['.', '[', '(']) {
            return None;
        }
        match self.held_expression(file, imports, reference, qualifier)? {
            Held::Types(types) => self.chain_targets(&types, &reference.name),
            _ => None,
        }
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
            let step = Step {
                name,
                call: false,
                tries: 0,
                callback: "",
            };
            held = self.held_step(held, step, site)?;
        }
        match held {
            Held::Types(types) => Some(types),
            _ => None,
        }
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
        match self.visited_by(file, imports, reference, callee, position)? {
            Held::Types(types) => Some(types),
            _ => None,
        }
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
        let given = match given {
            Held::Types(types) => return (declared == wanted).then_some(types),
            Held::Container(given) => given,
            _ => return None,
        };
        let declared = self.held(Written {
            text: declared.into(),
            file: symbol.file,
            scope: Some(callee - self.base[symbol.file as usize]),
        })?;
        let Held::Container(declared) = declared else {
            return None;
        };
        let text = match (
            typescript_text::container(&declared.text)?,
            typescript_text::container(&given.text)?,
        ) {
            (Container::List(name), Container::List(held))
            | (Container::Map(_, name), Container::Map(_, held))
            | (Container::Record(_, name), Container::Record(_, held))
                if name == wanted =>
            {
                held.to_owned().into()
            }
            _ => return None,
        };
        let Written { file, scope, .. } = given;
        match self.held(Written { text, file, scope })? {
            Held::Types(types) => Some(types),
            _ => None,
        }
    }

    /// Types of a type recorded with its arguments when they are not those of its name: none for a
    /// standard container, whose members are not those of its parts, and `Store` for
    /// `Maybe<Store>`.
    pub(super) fn kept_type(&self, file: u32, scope: Option<u32>, recorded: &str) -> Option<Ids> {
        if !self.is_ecmascript(file) {
            return None;
        }
        let held = self.held(Written {
            text: recorded.to_owned().into(),
            file,
            scope,
        });
        match held? {
            Held::Types(types) => {
                let text = recorded.strip_prefix(facts::FULL_TYPE_PREFIX)?;
                (typescript_text::unwrapped_utility(text).is_some()
                    || computed(text).is_some()
                    || self.applied_alias(file, scope, text).is_some())
                .then_some(types)
            }
            _ => Some(Ids::new()),
        }
    }
}
