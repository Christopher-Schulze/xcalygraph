//! Which overloads a call of Java, C#, Kotlin, Scala or Groovy can mean by its arguments (`SourceIdentityKind::CallArguments`).
//! An overload leaves when one argument cannot be passed to its parameter by the rules of the
//! language; what the text does not tell leaves nobody out.

use super::{Imports, Index, NONE, Outcome, Targets, split_list};
use crate::domain::facts::{self, Ref, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;
use crate::extract::call_arguments::{csharp_type, jvm_type, kotlin_form};

/// What is known of an argument.
#[derive(Clone, Copy, PartialEq)]
enum Argument<'t> {
    Unknown,
    Null,
    /// A lambda or method reference.
    Function,
    Type(&'t str),
}

/// How well an argument fits a parameter: the type itself, a wider number (the nearest first),
/// a type above it (the nearest first), its wrapper, or nothing that speaks against it.
const SAME: u8 = 40;
const WIDER: u8 = 39;
const ABOVE: u8 = 20;
const WRAPPED: u8 = 5;
const POSSIBLE: u8 = 1;
/// The signature does not show the parameter: it neither wins nor loses.
const UNSEEN: u8 = 0;

/// The fit of one argument and the parameter it goes to.
type Fit<'t> = (u8, &'t str);

const PRIMITIVES: [(&str, &str); 8] = [
    ("byte", "Byte"),
    ("short", "Short"),
    ("char", "Character"),
    ("int", "Integer"),
    ("long", "Long"),
    ("float", "Float"),
    ("double", "Double"),
    ("boolean", "Boolean"),
];

/// Classes of the platform that nothing extends.
const FINAL: [&str; 12] = [
    "String",
    "Class",
    "Integer",
    "Long",
    "Double",
    "Float",
    "Boolean",
    "Character",
    "Short",
    "Byte",
    "StringBuilder",
    "Guid",
];

/// Interfaces of final classes of the platform that parameters name.
const INTERFACES: [(&str, &[&str]); 4] = [
    (
        "String",
        &[
            "CharSequence",
            "Comparable",
            "Serializable",
            "Object",
            "IEnumerable",
            "IComparable",
            "IConvertible",
            "IEquatable",
            "ReadOnlySpan",
        ],
    ),
    // `typeof(Row)` in C#
    (
        "Type",
        &["MemberInfo", "ICustomAttributeProvider", "Object"],
    ),
    (
        "Class",
        &[
            "Type",
            "GenericDeclaration",
            "AnnotatedElement",
            "Serializable",
            "Object",
        ],
    ),
    (
        "StringBuilder",
        &["CharSequence", "Appendable", "Serializable", "Object"],
    ),
];

impl Index<'_> {
    /// Leaves out the overloads that the arguments exclude. One that is left is certain if the
    /// class of the receiver was; several stay inferred.
    pub(super) fn matching_overloads(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        forms: &str,
        targets: &Targets,
        confidence: Confidence,
    ) -> Option<Outcome> {
        let forms: Vec<&str> = forms.split(',').filter(|form| !form.is_empty()).collect();
        let names: Vec<Option<&str>> = forms.iter().map(|form| named(form).0).collect();
        let arguments: Vec<Argument<'_>> = forms
            .iter()
            .map(|form| self.argument(file, imports, reference, named(form).1))
            .collect();
        let receiver_form = (self.file_type(file) == Some(FileType::Kotlin))
            .then(|| reference.qualifier.as_deref().map(kotlin_form))
            .flatten()
            .unwrap_or_default();
        let receiver = self.argument(file, imports, reference, &receiver_form);
        let telling = arguments
            .iter()
            .chain([&receiver])
            .any(|argument| *argument != Argument::Unknown);
        if !telling && names.iter().all(Option::is_none) {
            return None;
        }
        let owner = |symbol: u32| {
            (
                self.symbols[symbol as usize].parent,
                self.owner_name(symbol),
            )
        };
        let mut kept: Targets = Targets::new();
        let mut owners = 0;
        let mut open: Vec<u32> = targets.iter().map(|&(symbol, _)| symbol).collect();
        while let Some(&first) = open.first() {
            let (group, rest): (Vec<u32>, Vec<u32>) = open
                .iter()
                .partition(|&&symbol| owner(symbol) == owner(first));
            open = rest;
            owners += 1;
            let fitting: Vec<(u32, Vec<Fit<'_>>)> = group
                .iter()
                .filter(|&&symbol| self.takes(symbol, reference.arity))
                .filter(|&&symbol| {
                    extended(&self.symbols[symbol as usize].signature, &reference.name).is_none_or(
                        |parameter| {
                            self.passes(file, imports, reference, &receiver, parameter, symbol, &[])
                                .is_some()
                        },
                    )
                })
                .filter_map(|&symbol| {
                    self.fit(file, imports, reference, &arguments, &names, symbol)
                        .map(|fit| (symbol, fit))
                })
                .collect();
            // The most specific one fits every argument at least as well as each other. Of an
            // unknown argument nothing is learned unless both take the same type.
            // `log(String, T)` comes before `log(String, Object...)` for all but an array.
            let plain = |argument: &Argument<'_>, ours: &Fit<'_>, theirs: &Fit<'_>| {
                // One `object` is an element of the list before it is a type argument.
                ours.0 != UNSEEN
                    && matches!(argument, Argument::Type(name)
                    if !name.ends_with("[]") && *name != "Object")
                    && theirs.1.ends_with("...")
                    && !ours.1.ends_with("...")
            };
            let beats = |ours: &[Fit<'_>], theirs: &[Fit<'_>]| {
                !theirs.iter().any(|theirs| theirs.0 == UNSEEN)
                    && arguments.iter().zip(ours.iter().zip(theirs)).any(
                        |(argument, (ours, theirs))| {
                            ours.0 > theirs.0 || plain(argument, ours, theirs)
                        },
                    )
                    && arguments.iter().zip(ours.iter().zip(theirs)).all(
                        |(argument, (ours, theirs))| match argument {
                            Argument::Type(_) => {
                                ours.0 >= theirs.0 || plain(argument, ours, theirs)
                            }
                            _ => ours.1 == theirs.1,
                        },
                    )
            };
            let best = fitting.iter().find(|(symbol, fit)| {
                fitting
                    .iter()
                    .all(|(other, theirs)| symbol == other || beats(fit, theirs))
            });
            match best {
                Some((symbol, _)) => kept.push((*symbol, confidence)),
                None if fitting.is_empty() => {
                    kept.extend(group.iter().map(|&symbol| (symbol, Confidence::Inferred)));
                }
                None => kept.extend(
                    fitting
                        .iter()
                        .map(|&(symbol, _)| (symbol, Confidence::Inferred)),
                ),
            }
        }
        if kept.len() == targets.len() {
            return None;
        }
        // Overloads of one class were inferred only because there were several.
        let certain = |symbol: u32| {
            !self.symbols[symbol as usize].signature.contains("(this ")
                || reference.qualifier.is_none()
                || !self.instance_method_named(&reference.name)
        };
        let single = kept.len() == 1 && owners == 1 && certain(kept[0].0);
        let confidence = if single {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        for target in &mut kept {
            target.1 = confidence;
        }
        Some(Outcome::Targets(kept, confidence))
    }

    /// The member `to` of `bind(row).to(..)`: the result of the method that `bind` was found to be
    /// has it. The arguments chose that method, the name alone would leave its overloads.
    pub(super) fn chained_member(
        &self,
        reference: &Ref,
        before: u32,
        confidence: Confidence,
    ) -> Option<Outcome> {
        let method = self.symbols.get(before as usize)?;
        let (types, known) = if method.kind.is_type() {
            (smallvec::smallvec![before], Confidence::Exact)
        } else {
            let result = *self.returns.get(&before)?;
            if type_variables(&method.signature).contains(&result)
                || colon_variables(&method.signature).contains(&result)
                || is_variable(result)
            {
                return None;
            }
            let scope = before - self.base[method.file as usize];
            self.resolve_type(method.file, None, Some(scope), result)?
        };
        let [class] = types.as_slice() else {
            return None;
        };
        let members = self.members(*class, &reference.name);
        if members.is_empty() {
            return None;
        }
        let (members, overload) = self.overloads(&members, reference.arity);
        let confidence = confidence.max(known).max(overload);
        let targets: Targets = members.iter().map(|&member| (member, confidence)).collect();
        Some(Outcome::Targets(targets, confidence))
    }

    /// Whether a method takes this many arguments.
    pub(super) fn takes(&self, symbol: u32, arity: u8) -> bool {
        let counted = matches!(
            self.file_type(self.symbols[symbol as usize].file),
            Some(FileType::CSharp | FileType::Kotlin | FileType::Scala | FileType::Groovy)
        );
        if counted {
            let symbol = &self.symbols[symbol as usize];
            // `store.Save(1)` of `Save(this Store store, int id)`
            let extension = symbol.signature.contains("(this ");
            let arity = usize::from(arity);
            return super::parameter_count(&symbol.signature, &symbol.name).is_none_or(
                |(required, total, open)| {
                    arity == usize::from(facts::NO_ARITY)
                        || (required..=total).contains(&arity)
                        || extension && (required..=total).contains(&(arity + 1))
                        || open && arity + 1 >= required
                },
            );
        }
        let symbol = &self.symbols[symbol as usize];
        let count = parameters(&symbol.signature, &symbol.name).map(|list| {
            (
                list.len(),
                list.last().is_some_and(|last| last.ends_with("...")),
            )
        });
        count.is_none_or(|(count, open)| {
            arity == facts::NO_ARITY
                || count == usize::from(arity)
                || open && usize::from(arity) + 1 >= count
        })
    }

    /// The inherited method that takes the arguments where the method of that name in the class
    /// itself does not: `json.getAsObject()` beside `getAsObject(String)`.
    pub(super) fn inherited_overload(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        forms: Option<&str>,
        symbol: u32,
    ) -> Option<u32> {
        let arguments: Vec<Argument<'_>> = forms
            .map(|forms| {
                let forms = forms.split(',');
                forms
                    .map(|form| self.argument(file, imports, reference, form))
                    .collect()
            })
            .unwrap_or_default();
        let takes = |symbol: u32| {
            self.takes(symbol, reference.arity)
                && (arguments.is_empty()
                    || self
                        .fit(file, imports, reference, &arguments, &[], symbol)
                        .is_some())
        };
        let class = self.symbols[symbol as usize].parent;
        if class == NONE || !self.symbols[symbol as usize].kind.is_callable() || takes(symbol) {
            return None;
        }
        let name = self.symbols[symbol as usize].name;
        let mut classes: Vec<u32> = self.supertypes.get(&class)?.to_vec();
        let mut at = 0;
        while at < classes.len() {
            let class = classes[at];
            at += 1;
            let fitting = self
                .members_direct(class, name.as_str())
                .into_iter()
                .find(|&member| takes(member));
            if fitting.is_some() {
                return fitting;
            }
            for &parent in self.supertypes.get(&class).into_iter().flatten() {
                if !classes.contains(&parent) {
                    classes.push(parent);
                }
            }
        }
        None
    }

    fn argument<'t>(
        &'t self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        form: &'t str,
    ) -> Argument<'t> {
        if let Some(name) = form.strip_prefix('=') {
            return Argument::Type(name);
        }
        let Some(path) = form.strip_prefix('@') else {
            return match form {
                "null" => Argument::Null,
                "->" => Argument::Function,
                _ => Argument::Unknown,
            };
        };
        let own = self.enclosing_type(file, reference.scope);
        let kotlin = matches!(
            self.file_type(file),
            Some(FileType::Kotlin | FileType::Scala | FileType::Groovy)
        );
        let mut parts = path.split('.');
        let first = parts.next().unwrap_or_default();
        let mut found = if first == "this" {
            own.map(|class| self.symbols[class as usize].name.as_str())
        } else if let Some(called) = first.strip_suffix("()") {
            own.and_then(|class| self.part_type(class, first))
                // `Row(1)`
                .or_else(|| {
                    let class = kotlin && called.starts_with(char::is_uppercase);
                    (class && self.types_by_name.contains_key(called)).then_some(called)
                })
                .or_else(|| kotlin.then(|| self.function_result("", called)).flatten())
        } else if kotlin && matches!(first, "KClass" | "Class") {
            Some(first)
        } else {
            self.binding(file, reference.scope, first, reference.line, reference.byte)
                .filter(|binding| binding.declared)
                .map(|binding| binding.type_name.as_str())
                // `val row = Row(1)`
                .or_else(|| {
                    let binding = kotlin
                        .then(|| {
                            self.binding(
                                file,
                                reference.scope,
                                first,
                                reference.line,
                                reference.byte,
                            )
                        })
                        .flatten()?;
                    let (types, _) = self.binding_type(file, imports, reference.scope, binding)?;
                    let name = self.symbols[*types.first()? as usize].name.as_str();
                    let same = |&class: &u32| self.symbols[class as usize].name.as_str() == name;
                    types.iter().all(same).then_some(name)
                })
                .or_else(|| self.field_type(own?, first))
                // `Color.RED`, `Rows.of(1)`
                .or_else(|| self.types_by_name.get(first).map(|_| first))
                .or_else(|| {
                    let class = self.constant_class(file, imports, reference, first)?;
                    Some(self.symbols[class as usize].name.as_str())
                })
        };
        for part in parts {
            found = found.and_then(|name| {
                match self
                    .types_by_name
                    .get(simple(name))
                    .map(|ids| ids.as_slice())
                {
                    Some([only]) => self.part_type(*only, part).or_else(|| {
                        let called = part.strip_suffix("()").filter(|_| kotlin)?;
                        self.function_result(simple(name), called)
                    }),
                    None if kotlin => self.function_result(simple(name), part.strip_suffix("()")?),
                    _ => None,
                }
            });
        }
        match found.map(simple) {
            Some(name) if !name.is_empty() && !is_variable(name) => {
                let csharp = self.file_type(file) == Some(FileType::CSharp);
                Argument::Type(if csharp {
                    csharp_type(name)
                } else if kotlin {
                    jvm_type(name)
                } else {
                    name
                })
            }
            _ => Argument::Unknown,
        }
    }

    /// The result that all Kotlin functions `name` outside of a class share, or all that extend the
    /// type `receiver`: `ClassName` of `fun KClass<*>.asClassName(): ClassName`.
    fn function_result(&self, receiver: &str, name: &str) -> Option<&str> {
        let mut results = self
            .by_name
            .get(name)?
            .iter()
            .filter(|&&function| {
                let symbol = &self.symbols[function as usize];
                symbol.kind.is_callable()
                    && self.file_type(symbol.file) == Some(FileType::Kotlin)
                    && match extended(&symbol.signature, name) {
                        Some(extended) => extended == receiver,
                        None => receiver.is_empty() && symbol.parent == NONE,
                    }
            })
            .map(|function| self.returns.get(function).copied());
        let first = results.next()??;
        results.all(|result| result == Some(first)).then_some(first)
    }

    /// The type of `name` or `name()` of a class: a field, a constant of an enum, or the result
    /// that all methods of the name share.
    fn part_type(&self, class: u32, part: &str) -> Option<&str> {
        let Some(method) = part.strip_suffix("()") else {
            let symbol = &self.symbols[class as usize];
            let constant = symbol.kind == SymKind::Enum
                && self
                    .members(class, part)
                    .iter()
                    .any(|&member| self.symbols[member as usize].kind == SymKind::Const);
            return if constant {
                Some(symbol.name.as_str())
            } else {
                self.field_type(class, part)
            };
        };
        let mut results = self.members(class, method).into_iter().map(|member| {
            let symbol = &self.symbols[member as usize];
            // A result with type arguments of its own, or an array, says too little.
            let plain = !type_variables(&symbol.signature)
                .iter()
                .any(|variable| self.returns.get(&member) == Some(variable))
                && !symbol
                    .signature
                    .split(&format!(" {method}("))
                    .next()
                    .unwrap_or_default()
                    .ends_with("[]");
            self.returns.get(&member).copied().filter(|_| plain)
        });
        let first = results.next()??;
        results.all(|result| result == Some(first)).then_some(first)
    }

    fn field_type(&self, class: u32, field: &str) -> Option<&str> {
        let mut classes = vec![class];
        let mut at = 0;
        while at < classes.len() {
            let class = classes[at];
            at += 1;
            if let Some(&name) = self.field_types.get(&(class, field)) {
                // `type:List<Row>` is a `List` here.
                let kept = name.strip_prefix(facts::FULL_TYPE_PREFIX);
                return Some(kept.map_or(name, |kept| kept.split('<').next().unwrap_or(kept)));
            }
            for &parent in self.supertypes.get(&class).into_iter().flatten() {
                if !classes.contains(&parent) {
                    classes.push(parent);
                }
            }
        }
        None
    }

    fn enclosing_type(&self, file: u32, scope: Option<u32>) -> Option<u32> {
        let mut symbol = scope? + self.base[file as usize];
        while symbol != NONE && !self.symbols[symbol as usize].kind.is_type() {
            symbol = self.symbols[symbol as usize].parent;
        }
        (symbol != NONE).then_some(symbol)
    }

    /// How each argument fits the parameters of an overload; `None` where one cannot.
    fn fit(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        arguments: &[Argument<'_>],
        names: &[Option<&str>],
        symbol: u32,
    ) -> Option<Vec<Fit<'_>>> {
        let candidate = &self.symbols[symbol as usize];
        let csharp = self.file_type(candidate.file) == Some(FileType::CSharp);
        let colon = matches!(
            self.file_type(candidate.file),
            Some(FileType::Kotlin | FileType::Scala)
        );
        let stated = colon
            .then(|| colon_parameters(&candidate.signature, &candidate.name))
            .flatten();
        let parameters = if colon {
            stated
                .as_ref()
                .map(|list| list.iter().map(|&(_, written)| written).collect())
        } else if csharp {
            csharp_parameters(&candidate.signature, &candidate.name).map(|mut list| {
                // `store.Load(1)` of `Load(this Store store, int id)`
                let through_class = reference.qualifier.as_deref().is_some_and(|qualifier| {
                    candidate.parent != NONE
                        && simple(qualifier)
                            == self.symbols[candidate.parent as usize].name.as_str()
                });
                if candidate.signature.contains("(this ")
                    && reference.qualifier.is_some()
                    && !through_class
                    && !list.is_empty()
                {
                    list.remove(0);
                }
                list
            })
        } else {
            parameters(&candidate.signature, &candidate.name)
        };
        let Some(parameters) = parameters else {
            return Some(vec![
                (UNSEEN, candidate.signature.as_str());
                arguments.len()
            ]);
        };
        let mut variables = if csharp {
            Vec::new()
        } else if colon {
            colon_variables(&candidate.signature)
        } else {
            type_variables(&candidate.signature)
        };
        if csharp {
            let class = (candidate.parent != NONE)
                .then(|| &self.symbols[candidate.parent as usize])
                .into_iter();
            for symbol in class.chain([candidate]) {
                variables.extend(csharp_variables(&symbol.signature, &symbol.name));
            }
        }
        let passes = |argument, parameter| {
            self.passes(
                file, imports, reference, argument, parameter, symbol, &variables,
            )
        };
        if arguments.is_empty() {
            return Some(Vec::new());
        }
        let last = *parameters.last()?;
        let place = |at: usize| match names.get(at).copied().flatten() {
            // `f(name = x)` needs a parameter of that name.
            Some(name) => stated.as_ref().map_or(Some(usize::MAX), |list| {
                list.iter().position(|&(known, _)| known == name)
            }),
            None => Some(at),
        };
        arguments
            .iter()
            .enumerate()
            .map(|(at, argument)| match parameters.get(place(at)?) {
                Some(parameter) if !parameter.ends_with("...") => {
                    Some((passes(argument, parameter)?, *parameter))
                }
                // Each further argument is an element, a single one may be the array.
                _ if last.ends_with("...") => {
                    let element = last.trim_end_matches("...");
                    if element == "?" {
                        return Some((POSSIBLE, last));
                    }
                    let array = matches!(argument, Argument::Type(name) if name.strip_suffix("[]").is_some_and(|of| of == element || of == "?"));
                    let fit = if array {
                        WRAPPED
                    } else {
                        passes(argument, element)?.min(WRAPPED)
                    };
                    Some((fit, last))
                }
                _ => None,
            })
            .collect()
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "both ends of one conversion with their files"
    )]
    fn passes(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        argument: &Argument<'_>,
        parameter: &str,
        candidate: u32,
        variables: &[&str],
    ) -> Option<u8> {
        let primitive = |name: &str| PRIMITIVES.iter().find(|(plain, _)| *plain == name);
        let open = variables.contains(&parameter) || is_variable(parameter);
        let given = match argument {
            Argument::Unknown => return Some(POSSIBLE),
            Argument::Null => return primitive(parameter).is_none().then_some(POSSIBLE),
            Argument::Function => {
                let value = primitive(parameter).is_some()
                    || FINAL.contains(&parameter)
                    || parameter == "Object"
                    || matches!(parameter, "List" | "Set" | "Map" | "Collection" | "KClass")
                    || parameter.ends_with("[]");
                // A lambda is no value of a class of the project.
                let class = !value && !open && {
                    let target_file = self.symbols[candidate as usize].file;
                    let scope = candidate - self.base[target_file as usize];
                    let csharp = self.file_type(target_file) == Some(FileType::CSharp);
                    self.resolve_type(target_file, None, Some(scope), parameter)
                        .is_some_and(|(types, _)| {
                            types.iter().all(|&class| {
                                let kind = self.symbols[class as usize].kind;
                                matches!(kind, SymKind::Class | SymKind::Struct | SymKind::Enum)
                                    || csharp && kind == SymKind::Iface
                            })
                        })
                };
                return (!value && !class).then_some(POSSIBLE);
            }
            Argument::Type(name) => *name,
        };
        if given == parameter {
            return Some(SAME);
        }
        // `(Row) -> Unit` takes no value, a cut signature shows no type.
        if parameter == "Function" {
            return (given == "Object").then_some(POSSIBLE);
        }
        if parameter == "?" {
            return Some(POSSIBLE);
        }
        if parameter == "Object" || open {
            return Some(POSSIBLE);
        }
        if let Some((plain, boxed)) = primitive(given) {
            let wider: &[&str] = match *plain {
                "byte" => &["short", "int", "long", "float", "double"],
                "short" | "char" => &["int", "long", "float", "double"],
                "int" => &["long", "float", "double", "decimal"],
                "long" => &["float", "double", "decimal"],
                "float" => &["double"],
                _ => &[],
            };
            if let Some(steps) = wider.iter().position(|wide| *wide == parameter) {
                return Some(WIDER - steps as u8);
            }
            if parameter == *boxed {
                return Some(WRAPPED);
            }
            let shared = matches!(parameter, "Comparable" | "Serializable")
                || parameter == "Number" && !matches!(*plain, "char" | "boolean");
            return shared.then_some(POSSIBLE);
        }
        if primitive(parameter).is_some() {
            // Only its own wrapper is unpacked.
            let (plain, _) = PRIMITIVES.iter().find(|(_, boxed)| *boxed == given)?;
            return (*plain == parameter).then_some(WRAPPED);
        }
        if given == "Object" || FINAL.contains(&parameter) {
            return None;
        }
        if let Some((_, interfaces)) = INTERFACES.iter().find(|(name, _)| *name == given) {
            return interfaces.contains(&parameter).then_some(ABOVE);
        }
        if given.ends_with("[]") != parameter.ends_with("[]") {
            return None;
        }
        if given.ends_with("[]") {
            return (given == "?[]").then_some(POSSIBLE);
        }
        let target_file = self.symbols[candidate as usize].file;
        let target_scope = candidate - self.base[target_file as usize];
        let wanted = self.resolve_type(target_file, None, Some(target_scope), parameter);
        let known = self.resolve_type(file, Some(imports), reference.scope, given);
        match (known, wanted) {
            // A class of the platform never extends one of the project.
            // Several classes of the name: one of them has to fit.
            (None, Some((wanted, _))) => self
                .types_by_name
                .get(given)?
                .iter()
                .any(|&class| self.inherits(&[class], parameter, Some(&wanted)).is_some())
                .then_some(POSSIBLE),
            (None, None) => Some(POSSIBLE),
            (Some((given, _)), wanted) => {
                let wanted = wanted.map(|(wanted, _)| wanted);
                self.inherits(&given, parameter, wanted.as_deref())
            }
        }
    }

    /// Whether a class of the project is the wanted type or has it above itself.
    fn inherits(&self, given: &[u32], parameter: &str, wanted: Option<&[u32]>) -> Option<u8> {
        let mut classes: Vec<(u32, u8)> = given.iter().map(|&class| (class, 0)).collect();
        let mut at = 0;
        let mut platform = false;
        while at < classes.len() {
            let (class, steps) = classes[at];
            at += 1;
            let above = ABOVE.saturating_sub(steps).max(WRAPPED + 1);
            if wanted.is_some_and(|wanted| wanted.contains(&class)) {
                return Some(above);
            }
            let parents = self
                .supertypes
                .get(&class)
                .map_or(&[][..], |ids| ids.as_slice());
            let symbol = &self.symbols[class as usize];
            let stated = if matches!(
                self.file_type(symbol.file),
                Some(FileType::CSharp | FileType::Kotlin)
            ) {
                csharp_parents(&symbol.signature)
            } else {
                stated_parents(&symbol.signature)
            };
            for name in stated {
                if wanted.is_none() && name == parameter {
                    return Some(above);
                }
                platform |= !parents
                    .iter()
                    .any(|&parent| *self.symbols[parent as usize].name == *name);
            }
            for &parent in parents {
                if !classes.iter().any(|(known, _)| *known == parent) {
                    classes.push((parent, steps + 1));
                }
            }
        }
        // `class Row extends ArrayList` may be any interface of the platform.
        (wanted.is_none() && platform).then_some(POSSIBLE)
    }
}

/// The parameter a form is for and the form itself: `name:=String`.
fn named(form: &str) -> (Option<&str>, &str) {
    match form.split_once(':') {
        Some((name, form)) => (Some(name), form),
        None => (None, form),
    }
}

/// `KClass` of `fun KClass<*>.asTypeName()`, the type that a Kotlin function extends.
fn extended<'t>(signature: &'t str, name: &str) -> Option<&'t str> {
    let head = &signature[..signature.find(&format!(".{name}("))?];
    let (_, written) = head.split_once("fun ")?;
    let mut written = written.trim_start();
    if written.starts_with('<') {
        let close = super::chains::closing(written.as_bytes(), 0, b'<', b'>')?;
        written = written[close + 1..].trim_start();
    }
    let end = written.find(['<', '?', ' ']).unwrap_or(written.len());
    Some(jvm_type(simple(&written[..end])))
}

/// The names and types of the parameters of a Kotlin or Scala function in the words of Java,
/// `String...` for a variable number, `Function` for `(Row) -> Unit`; `None` for a signature that
/// was cut.
fn colon_parameters<'t>(signature: &'t str, name: &str) -> Option<Vec<(&'t str, &'t str)>> {
    let open = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '[']))?;
    let open = open + signature[open..].find('(')?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    split_colon(&signature[open + 1..close])
        .into_iter()
        .map(|parameter| {
            let Some((name, written)) = parameter.split_once(':') else {
                // A long signature keeps the names alone.
                return Some((parameter.split_whitespace().next_back()?, "?"));
            };
            let list = name.split_whitespace().any(|word| word == "vararg");
            let name = name.split_whitespace().next_back()?;
            let written = written.split(" = ").next()?.trim();
            let list = list || written.ends_with('*') && !written.ends_with("<*");
            if written.contains("->") || written.contains("=>") {
                return Some((name, if list { "?..." } else { "Function" }));
            }
            let end = written
                .find(['<', '[', '?', '*', ' '])
                .unwrap_or(written.len());
            let class = jvm_type(simple(&written[..end]));
            if !list {
                return Some((name, class));
            }
            Some((
                name,
                match class {
                    "String" => "String...",
                    "Object" => "Object...",
                    _ => "?...",
                },
            ))
        })
        .collect()
}

/// The parts between top-level commas; the arrow of `(Row) -> Unit` closes no bracket.
fn split_colon(list: &str) -> Vec<&str> {
    let (mut depth, mut start, mut before) = (0_i32, 0, ' ');
    let mut parts = Vec::new();
    for (at, ch) in list.char_indices() {
        match ch {
            '(' | '<' | '[' | '{' => depth += 1,
            '>' if matches!(before, '-' | '=') => {}
            ')' | '>' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(list[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
        before = ch;
    }
    parts.push(list[start..].trim());
    parts.retain(|part| !part.is_empty());
    parts
}

/// The type parameters of `fun <T : Row> of(...)` and `def of[T](...)`.
fn colon_variables(signature: &str) -> Vec<&str> {
    let text = match (signature.split_once("fun <"), signature.split_once("def ")) {
        (Some((_, rest)), _) => rest,
        (None, Some((_, rest))) => match rest.split_once('[') {
            Some((name, rest)) if !name.contains('(') => rest,
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    split_list(text.split(['>', ']']).next().unwrap_or_default())
        .into_iter()
        .filter_map(|part| part.split([':', ' ', '<']).find(|word| !word.is_empty()))
        .collect()
}

/// `T`, `E1`: a type parameter, not a class.
fn is_variable(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(char::is_uppercase) && chars.all(|ch| ch.is_ascii_digit())
}

/// The last part of a qualified name.
fn simple(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// The names of the parameter types of a method without type arguments, `String...` for the
/// last of a variable number; `None` for a signature that was cut.
fn parameters<'t>(signature: &'t str, name: &str) -> Option<Vec<&'t str>> {
    let open = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with('('))?;
    let mut depth = 0_usize;
    let mut close = None;
    for (at, ch) in signature[open..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + at);
                    break;
                }
            }
            _ => {}
        }
    }
    let list = &signature[open + 1..close?];
    if list.trim().is_empty() {
        return Some(Vec::new());
    }
    split_list(list).into_iter().map(parameter_type).collect()
}

/// `String` of `final @Nullable String name`, `Map` of `Map<String, Row> rows`.
fn parameter_type(parameter: &str) -> Option<&str> {
    let mut text = parameter;
    loop {
        text = text.trim_start();
        if let Some(rest) = text.strip_prefix("final ") {
            text = rest;
        } else if text.starts_with('@') {
            let end = text.find(|ch: char| ch.is_whitespace() || ch == '(')?;
            text = &text[end..];
            if text.starts_with('(') {
                text = &text[text.find(')')? + 1..];
            }
        } else {
            break;
        }
    }
    if !names_parameter(text) {
        return shown_type(text);
    }
    let name_start = text.rfind(|ch: char| ch.is_whitespace() || ch == '.')? + 1;
    let written = text[..name_start].trim_end();
    if text[..name_start].ends_with("...") || written.ends_with("...") {
        // `String... rest`: the dots stay with the type.
        let start = written
            .trim_end_matches('.')
            .rfind([' ', '.'])
            .map_or(0, |at| at + 1);
        let element = &written[start..];
        return if element.contains('<') {
            None
        } else {
            Some(element)
        };
    }
    let end = written.find('<').unwrap_or(written.len());
    let array = written.ends_with("[]") && end < written.len();
    if array {
        return None;
    }
    Some(simple(&written[..end]))
}

/// Whether a name follows the type; a long signature keeps the types alone.
fn names_parameter(text: &str) -> bool {
    let mut depth = 0_i32;
    text.chars().any(|ch| {
        match ch {
            '<' | '[' | '(' => depth += 1,
            '>' | ']' | ')' => depth -= 1,
            _ => {}
        }
        depth == 0 && ch.is_whitespace()
    }) || text
        .split_once("...")
        .is_some_and(|(_, name)| !name.is_empty())
}

/// `Map` of `Map<String, Row>`, `String...` and `int[]` as they are.
fn shown_type(text: &str) -> Option<&str> {
    let end = text.find('<').unwrap_or(text.len());
    if end == text.len() {
        return Some(simple_type(text));
    }
    (!text.ends_with("[]") && !text.ends_with("...")).then(|| simple(&text[..end]))
}

/// `Row...` of `a.b.Row...`
fn simple_type(text: &str) -> &str {
    let plain = text.trim_end_matches("...");
    &text[plain.rfind('.').map_or(0, |at| at + 1)..]
}

/// The type parameters that a method declares: `<T, E extends Row> T of(...)`.
fn type_variables(signature: &str) -> Vec<&str> {
    let Some(open) = signature.find('<') else {
        return Vec::new();
    };
    let before = signature[..open].trim_end();
    let declares = before.is_empty()
        || before.ends_with(|ch: char| ch.is_lowercase())
            && before.split_whitespace().all(|word| {
                matches!(
                    word,
                    "public"
                        | "protected"
                        | "private"
                        | "static"
                        | "final"
                        | "abstract"
                        | "default"
                        | "synchronized"
                        | "native"
                        | "strictfp"
                ) || word.starts_with('@')
            });
    if !declares {
        return Vec::new();
    }
    let mut depth = 0;
    for (at, ch) in signature[open..].char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return split_list(&signature[open + 1..open + at])
                        .into_iter()
                        .filter_map(|part| part.split_whitespace().next())
                        .collect();
                }
            }
            _ => {}
        }
    }
    Vec::new()
}

/// The names of the parameter types of a C# method in the words of Java, `String...` for
/// `params string[]`; `None` for a signature that was cut.
fn csharp_parameters<'t>(signature: &'t str, name: &str) -> Option<Vec<&'t str>> {
    let open = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '<']))?;
    let open = open + signature[open..].find('(')?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    split_list(&signature[open + 1..close])
        .into_iter()
        .map(|parameter| {
            let mut text = parameter.split(" =").next()?.trim();
            while text.starts_with('[') {
                text = text[text.find(']')? + 1..].trim_start();
            }
            let mut list = false;
            while let Some((word, rest)) = text.split_once(' ') {
                match word {
                    "this" | "ref" | "out" | "in" | "scoped" | "readonly" => text = rest,
                    "params" => {
                        list = true;
                        text = rest;
                    }
                    _ => break,
                }
            }
            let written = if names_parameter(text) {
                text[..text.rfind(' ')?].trim_end()
            } else {
                text
            };
            let written = written.trim_end_matches('?');
            if list {
                return written.strip_suffix("[]").map(|element| match element {
                    "string" => "String...",
                    "object" => "Object...",
                    _ => "?...",
                });
            }
            if written.ends_with("[]") {
                return (!written.contains('<')).then_some(written);
            }
            let end = written.find('<').unwrap_or(written.len());
            Some(csharp_type(simple(&written[..end])))
        })
        .collect()
}

/// The type parameters behind a name: `Send<TRow>(TRow row)`, `class Row<T>`.
fn csharp_variables<'t>(signature: &'t str, name: &str) -> Vec<&'t str> {
    signature
        .match_indices(name)
        .find_map(|(at, _)| signature[at + name.len()..].strip_prefix('<'))
        .and_then(|rest| rest.split('>').next())
        .map(|list| {
            list.split(',')
                .filter_map(|part| part.split_whitespace().next_back())
                .collect()
        })
        .unwrap_or_default()
}

/// The names behind the `:` of a C# class.
fn csharp_parents(signature: &str) -> Vec<&str> {
    let Some((_, parents)) = signature.split_once(" : ") else {
        return Vec::new();
    };
    let parents = parents.split(" where ").next().unwrap_or_default();
    split_list(parents)
        .into_iter()
        .filter_map(|parent| parent.split(['<', '(']).next())
        .map(|parent| simple(parent.trim()))
        .collect()
}

/// The names behind `extends` and `implements`.
fn stated_parents(signature: &str) -> Vec<&str> {
    let Some(start) = ["extends ", "implements "]
        .iter()
        .filter_map(|word| signature.find(word))
        // `class Row<T extends Cell>` states a bound first.
        .min()
    else {
        return Vec::new();
    };
    signature[start..]
        .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.' | '$')))
        .filter(|word| !matches!(*word, "" | "extends" | "implements" | "permits"))
        .map(simple)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csharp_signatures_name_their_parameter_types() {
        for (signature, expected) in [
            (
                "Task<R> Of<R>(IRequest<R> request, CancellationToken token = default)",
                Some(vec!["IRequest", "CancellationToken"]),
            ),
            (
                "static void Of(this a.Store store, [Caller] string? name, params string[] rest)",
                Some(vec!["Store", "String", "String..."]),
            ),
            (
                "void Of(ref int a, object b = null, int[] c)",
                Some(vec!["int", "Object", "int[]"]),
            ),
            ("void Of(int a, Lo", None),
            (
                "void Of(this Row, string? = …, List<a.B>, params object[])",
                Some(vec!["Row", "String", "List", "Object..."]),
            ),
        ] {
            assert_eq!(csharp_parameters(signature, "Of"), expected, "{signature}");
        }
        assert_eq!(csharp_variables("Task Of<A, B>(A a)", "Of"), ["A", "B"]);
        assert_eq!(
            csharp_parents("public class A<T> : b.B<T>, IC where T : D"),
            ["B", "IC"]
        );
    }

    #[test]
    fn kotlin_signatures_name_their_parameters() {
        for (signature, expected) in [
            (
                "public fun of(a: Int, b: KClass<*>, c: a.Row? = null, vararg d: Any): Row",
                Some(vec![
                    ("a", "int"),
                    ("b", "KClass"),
                    ("c", "Row"),
                    ("d", "Object..."),
                ]),
            ),
            (
                "fun <T : Any> List<T>.of(block: (T) -> Unit, rows: Map<String, Row>)",
                Some(vec![("block", "Function"), ("rows", "Map")]),
            ),
            (
                "def of[T](a: T, b: String*)",
                Some(vec![("a", "T"), ("b", "String...")]),
            ),
            (
                "fun of(name, vararg rest)",
                Some(vec![("name", "?"), ("rest", "?")]),
            ),
            ("fun of(a: Int, b", None),
        ] {
            assert_eq!(colon_parameters(signature, "of"), expected, "{signature}");
        }
        assert_eq!(colon_variables("fun <T : Any, R> of(a: T)"), ["T", "R"]);
        assert_eq!(extended("fun KClass<*>.of(a: Int)", "of"), Some("KClass"));
        assert_eq!(extended("fun <T> a.Row<T>.of()", "of"), Some("Row"));
        assert_eq!(extended("fun of()", "of"), None);
    }

    #[test]
    fn signatures_name_their_parameter_types() {
        for (signature, expected) in [
            (
                "public <T> T of(String a, Class<T> b)",
                Some(vec!["String", "Class"]),
            ),
            (
                "void of(final @Nullable java.util.Map<String, Row> m, int[] n)",
                Some(vec!["Map", "int[]"]),
            ),
            (
                "static void of(@Named(\"x\") String a, String... rest)",
                Some(vec!["String", "String..."]),
            ),
            ("void of()", Some(vec![])),
            (
                "void of(Map<String, Row>, a.Row, int[], String...)",
                Some(vec!["Map", "Row", "int[]", "String..."]),
            ),
            ("void of(String a, Lo", None),
        ] {
            assert_eq!(parameters(signature, "of"), expected, "{signature}");
        }
        assert_eq!(
            type_variables("public static <T, E extends Row<T>> T of(E e)"),
            ["T", "E"]
        );
        assert!(type_variables("Map<String, Row> of(Row r)").is_empty());
        assert_eq!(
            stated_parents("class A extends B<C> implements d.D"),
            ["B", "C", "D"]
        );
    }
}
