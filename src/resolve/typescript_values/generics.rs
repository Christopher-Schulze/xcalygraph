//! What the type parameters of a class or function stand for: `T` is `Row` in `box.get()` of
//! `box: Box<Row>`, in `pick(rows)` of `pick<T>(of: T[]): T` and in `class Rows extends Box<Row>`.

use super::{Held, PRIMITIVES, Site, Written, computed};
use crate::domain::facts::{self, SymKind};
use crate::domain::name::Name;
use crate::domain::typescript_text::{self, Container};
use crate::resolve::chains;
use crate::resolve::{
    DepthGuard, Ids, Imports, Index, Ref, receiver_call, typescript_function_parameter,
};
use std::rc::Rc;

/// Type parameters and their values, the inner declaration first; `None` where nothing is known.
pub(super) type Given = Option<Rc<[(Name, Option<Held<'static>>)]>>;

/// Arguments of a call that are looked at.
const MOST_ARGUMENTS: usize = 6;

/// The value of the type parameter `name`.
pub(super) fn given_as<'g>(given: &'g Given, name: &str) -> Option<&'g Held<'static>> {
    let (_, value) = given.as_ref()?.iter().find(|(known, _)| *known == *name)?;
    value.as_ref()
}

/// `given` behind the parameters `names` of a declaration inside, which hide the same names.
fn inside(names: &[&str], found: Vec<Option<Held<'static>>>, given: Given) -> Given {
    if given.is_none() && found.iter().all(Option::is_none) {
        return None;
    }
    let own = names.iter().map(|name| Name::from(*name)).zip(found);
    let outer = given.iter().flat_map(|given| given.iter().cloned());
    Some(own.chain(outer).collect())
}

fn mentions(text: &str, names: &[&str]) -> bool {
    text.split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')))
        .any(|word| names.contains(&word))
}

impl<'a> Index<'a> {
    /// What `Box<Row>`, written somewhere, gives the parameters of `class Box<T>`.
    pub(super) fn type_arguments(&self, class: u32, written: &Written<'a>) -> Given {
        let names = self.parameter_names(class)?;
        let (_, arguments) = written.text.split_once('<')?;
        let arguments = arguments.strip_suffix('>')?;
        // `new Box(row)`, kept as `Box<=row>`
        if let Some(arguments) = arguments.strip_prefix('=') {
            let site = Site {
                file: written.file,
                imports: self.file_imports.get(written.file as usize)?,
                reference: &receiver_call("", written.scope, u32::MAX, facts::NO_BYTE),
            };
            let arguments = format!("({arguments})");
            return match self.constructed(class, &arguments, site) {
                Held::Applied(_, given) => given,
                _ => None,
            };
        }
        let arguments = typescript_text::split(arguments, b',');
        let found: Vec<_> = arguments
            .into_iter()
            .take(names.len())
            .map(|argument| self.held(written.with(argument)).map(Held::kept))
            .collect();
        self.default_arguments(class, found)
    }

    /// The type parameters of a class with the arguments `found`, and what the others are without
    /// one: `interface Serve<T, E = Events<T>>`.
    pub(super) fn default_arguments(
        &self,
        class: u32,
        mut found: Vec<Option<Held<'static>>>,
    ) -> Given {
        let names = self.parameter_names(class)?;
        let symbol = &self.symbols[class as usize];
        let (_, list, _) = typescript_text::declared_parameters(&symbol.signature)?;
        let _guard = super::DepthGuard::enter()?;
        for declared in typescript_text::split(list, b',').iter().skip(found.len()) {
            let default = typescript_text::split(declared, b'=');
            let held = default.get(1).and_then(|text| {
                self.held(Written {
                    text: (*text).to_owned().into(),
                    file: symbol.file,
                    scope: Some(class - self.base[symbol.file as usize]),
                    given: inside(&names, found.clone(), None),
                })
            });
            found.push(held.map(Held::kept));
        }
        found.resize(names.len(), None);
        inside(&names, found, None)
    }

    /// The same for the parameters of `owner`, a type that `class` is or extends.
    pub(super) fn given_above(&self, class: u32, given: &Given, owner: u32) -> Given {
        if class == owner {
            return given.clone();
        }
        let above = self.symbols.get(owner as usize)?;
        typescript_text::declared_parameters(&above.signature)?;
        let _guard = DepthGuard::enter()?;
        let symbol = &self.symbols[class as usize];
        let scope = Some(class - self.base[symbol.file as usize]);
        typescript_text::heritage(&symbol.signature)
            .into_iter()
            .find_map(|parent| {
                let name = typescript_text::plain_name(parent)?;
                let (types, _) = self.resolve_type(symbol.file, None, scope, name)?;
                let next = types
                    .into_iter()
                    .find(|&next| next == owner || self.declaring_types(next).contains(&owner))?;
                let written = Written {
                    text: parent.to_owned().into(),
                    file: symbol.file,
                    scope,
                    given: given.clone(),
                };
                self.given_above(next, &self.type_arguments(next, &written), owner)
            })
    }

    /// What the parameters of the function `callee` stand for in a call with `arguments`, written
    /// `<Row>(1)` or `(rows)`; `given` tells those of the class around it.
    pub(super) fn call_arguments(
        &self,
        callee: u32,
        arguments: &str,
        given: Given,
        site: Site<'_>,
    ) -> Given {
        let signature = &self.symbols[callee as usize].signature;
        let Some((names, _, rest)) = typescript_text::declared_parameters(signature) else {
            return given;
        };
        let found = self.told(callee, &names, rest, arguments, &given, site);
        inside(&names, found.unwrap_or_default(), given)
    }

    /// The object that `new Box<Row>()` or `new Box(row)` makes.
    pub(super) fn constructed(&self, class: u32, arguments: &str, site: Site<'_>) -> Held<'a> {
        let signature = &self.symbols[class as usize].signature;
        let Some((names, ..)) = typescript_text::declared_parameters(signature) else {
            return Held::Types(smallvec::smallvec![class]);
        };
        let constructor = self
            .members(class, "constructor")
            .into_iter()
            .find(|&member| self.symbols[member as usize].parent == class);
        let (home, parameters) = constructor.map_or((class, ""), |constructor| {
            let signature = &self.symbols[constructor as usize].signature;
            let open = signature.find('(').unwrap_or(signature.len());
            (constructor, &signature[open..])
        });
        let found = self.told(home, &names, parameters, arguments, &None, site);
        self.applied(class, inside(&names, found.unwrap_or_default(), None))
    }

    /// The values of `names`, which the declaration `home` has the `parameters` with.
    fn told(
        &self,
        home: u32,
        names: &[&str],
        parameters: &str,
        arguments: &str,
        given: &Given,
        site: Site<'_>,
    ) -> Option<Vec<Option<Held<'static>>>> {
        let mut found = vec![None; names.len()];
        if let Some(explicit) = arguments.strip_prefix('<') {
            let (_, end) = typescript_text::type_parameter_names(explicit)?;
            let explicit = typescript_text::split(&explicit[..end], b',');
            for (place, argument) in found.iter_mut().zip(explicit) {
                let written = Written {
                    text: argument.to_owned().into(),
                    file: site.file,
                    scope: site.reference.scope,
                    given: None,
                };
                *place = self.held(written).map(Held::kept);
            }
            return Some(found);
        }
        let arguments = arguments.strip_prefix('(')?.strip_suffix(')')?;
        let file = self.symbols[home as usize].file;
        let arguments = typescript_text::split(arguments, b',');
        for (position, argument) in arguments.into_iter().take(MOST_ARGUMENTS).enumerate() {
            let Some(declared) = typescript_function_parameter(parameters, position) else {
                break;
            };
            if !mentions(&declared, names) {
                continue;
            }
            let home = Written {
                text: declared.into(),
                file,
                scope: Some(home - self.base[file as usize]),
                given: given.clone(),
            };
            self.infer_from(&home, argument, names, &mut found, site);
        }
        Some(found)
    }

    /// What `argument` tells about the parameter `declared` of a function.
    fn infer_from(
        &self,
        declared: &Written<'a>,
        argument: &str,
        names: &[&str],
        found: &mut [Option<Held<'static>>],
        site: Site<'_>,
    ) -> Option<()> {
        let argument = argument.trim();
        // `run: (row: Row) => U` and `(row) => row.page()`
        if typescript_text::made(&declared.text).is_none()
            && let Some((parameters, result)) = typescript_text::function_type(&declared.text)
        {
            let given = match typescript_text::callback_value(argument) {
                Some((parameter, value)) => {
                    let steps = chains::indexed_steps(value);
                    let own = steps.as_ref().and_then(|steps| steps.split_first());
                    match own.filter(|(first, _)| first.name == parameter && !first.call) {
                        Some((_, rest)) => {
                            let first = typescript_function_parameter(parameters, 0)?;
                            let mut first = declared.with(&first);
                            first.given = inside(names, found.to_vec(), first.given);
                            let mut value = self.held(first)?;
                            for step in rest {
                                value = self.held_step(value, *step, site)?;
                            }
                            value
                        }
                        None => self.held_at(value, site)?,
                    }
                }
                // `rows.map(toPage)`
                None => {
                    typescript_text::plain_name(argument)?;
                    self.held_at(&format!("{argument}()"), site)?
                }
            };
            self.infer(&declared.with(result), given, names, found);
            return Some(());
        }
        // A class handed over is no object of it.
        let class = typescript_text::plain_name(argument)
            .filter(|name| name.starts_with(char::is_uppercase))
            .filter(|name| {
                let place = site.reference;
                self.binding(site.file, place.scope, name, place.line, place.byte)
                    .is_none()
            })
            .and_then(|name| {
                self.resolve_type(site.file, Some(site.imports), site.reference.scope, name)
            });
        let value = match class {
            Some((types, _)) => Held::Maker(Box::new(Held::Types(types))),
            None => self.held_at(argument, site)?,
        };
        self.infer(declared, value, names, found);
        Some(())
    }

    /// Type of the parameter of a callback that `callee` calls, declared to take `inner`:
    /// `rows.each((row) => ..)`. The receiver in `chain` tells what the parameters of its class are.
    pub(in crate::resolve) fn given_parameter(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        chain: &str,
        callee: u32,
        inner: &str,
    ) -> Option<Ids> {
        let symbol = &self.symbols[callee as usize];
        if !self.holds_containers(symbol.file) {
            return None;
        }
        let owner = self.symbols.get(symbol.parent as usize);
        let names = owner.and_then(|it| typescript_text::declared_parameters(&it.signature));
        let given = names
            .filter(|(names, ..)| mentions(inner, names))
            .and_then(|_| {
                let site = Site {
                    file,
                    imports,
                    reference,
                };
                let steps = chains::tagged_steps(chain)?;
                let (_, receiver) = steps.split_last()?;
                let (first, rest) = receiver.split_first()?;
                let mut held = self.held_head(file, imports, reference, *first)?;
                for step in rest {
                    held = self.held_step(held, *step, site)?;
                }
                let (class, given) = match held {
                    Held::Applied(class, given) => (class, given),
                    held => (*held.types()?.first()?, None),
                };
                self.given_above(class, &given, symbol.parent)
            });
        self.held(Written {
            text: inner.to_owned().into(),
            file: symbol.file,
            scope: Some(callee - self.base[symbol.file as usize]),
            given,
        })?
        .types()
    }

    fn held_at(&self, expression: &str, site: Site<'_>) -> Option<Held<'a>> {
        self.held_expression(site.file, site.imports, site.reference, expression)
    }

    /// Reads the values of `names` off a value of the type `declared`; the first one counts.
    pub(super) fn infer(
        &self,
        declared: &Written<'a>,
        value: Held<'a>,
        names: &[&str],
        found: &mut [Option<Held<'static>>],
    ) -> Option<()> {
        let text = &*declared.text;
        let mut arms = typescript_text::arms(text);
        arms.retain(|arm| !PRIMITIVES.contains(arm));
        if arms.len() > 1 {
            // `T | T[]`: a list is the second of them.
            arms.sort_by_key(|arm| names.contains(arm));
            for arm in arms {
                self.infer(&declared.with(arm), value.clone(), names, found);
            }
            return Some(());
        }
        let text = *arms.first()?;
        if let Some(at) = names.iter().position(|name| *name == text) {
            found[at].get_or_insert_with(|| value.kept());
            return Some(());
        }
        let inner = typescript_text::unwrapped_utility(text)
            .or_else(|| computed(text).and_then(|(name, of)| (name != "ReturnType").then_some(of)));
        if let Some(inner) = inner {
            return self.infer(&declared.with(inner), value, names, found);
        }
        if let Some(made) = typescript_text::made(text) {
            let Held::Maker(value) = value else {
                return None;
            };
            return self.infer(&declared.with(made), *value, names, found);
        }
        match typescript_text::container(text) {
            Some(Container::List(element)) => {
                let value = self.element(&value)?;
                return self.infer(&declared.with(element), value, names, found);
            }
            Some(Container::Tuple(parts)) => {
                let Held::Parts(values) = value else {
                    return None;
                };
                for (part, value) in parts.into_iter().zip(values) {
                    if let Some(value) = value {
                        self.infer(&declared.with(part), value, names, found);
                    }
                }
                return Some(());
            }
            Some(Container::Map(key, held) | Container::Record(key, held)) => {
                let Held::Container(value) = value else {
                    return None;
                };
                let (Container::Map(own_key, own_held) | Container::Record(own_key, own_held),) =
                    (typescript_text::container(&value.text)?,)
                else {
                    return None;
                };
                for (part, own) in [(key, own_key), (held, own_held)] {
                    if let Some(own) = self.held(value.with(own)) {
                        self.infer(&declared.with(part), own, names, found);
                    }
                }
                return Some(());
            }
            Some(Container::Object(_)) => return None,
            None => {}
        }
        let name = typescript_text::plain_name(text).filter(|name| name.len() < text.len())?;
        let (types, _) = self.resolve_type(declared.file, None, declared.scope, name)?;
        let &[target] = types.as_slice() else {
            return None;
        };
        let symbol = &self.symbols[target as usize];
        let constructs = (target, facts::CONSTRUCT_SIGNATURE);
        let parameters = self.parameter_names(target)?;
        let mut own = vec![None; parameters.len()];
        if symbol.kind == SymKind::Alias {
            // `type Constructor<T> = new () => T`
            let aliased = Written {
                text: self.aliased(target)?.into_owned().into(),
                file: symbol.file,
                scope: Some(target - self.base[symbol.file as usize]),
                given: None,
            };
            let _guard = DepthGuard::enter()?;
            self.infer(&aliased, value, &parameters, &mut own);
        } else if let Some(item) = self.index_signature(target) {
            // `interface Rows<T> { [id: string]: T }`
            let listed = Written {
                text: format!("Record<string, {item}>").into(),
                file: symbol.file,
                scope: Some(target - self.base[symbol.file as usize]),
                given: None,
            };
            self.infer(&listed, value, &parameters, &mut own);
        } else if let Some(made) = self.field_types.get(&constructs) {
            // `interface Type<T> { new (): T }`
            let Held::Maker(value) = value else {
                return None;
            };
            let made = Written {
                text: (*made).into(),
                file: symbol.file,
                scope: Some(target - self.base[symbol.file as usize]),
                given: None,
            };
            self.infer(&made, *value, &parameters, &mut own);
        } else if let Held::Applied(class, given) = value {
            let given = self.given_above(class, &given, target);
            for (place, name) in own.iter_mut().zip(&parameters) {
                *place = given_as(&given, name).cloned();
            }
        } else {
            let types: Ids = value.types()?;
            let &[class] = types.as_slice() else {
                return None;
            };
            let given = self.given_above(class, &None, target);
            for (place, name) in own.iter_mut().zip(&parameters) {
                *place = given_as(&given, name).cloned();
            }
        }
        let (_, arguments) = text.split_once('<')?;
        let arguments = typescript_text::split(arguments.strip_suffix('>')?, b',');
        for (argument, value) in arguments.into_iter().zip(own) {
            if let Some(value) = value {
                self.infer(&declared.with(argument), value, names, found);
            }
        }
        Some(())
    }
}
