//! Which overload a Swift call means by the labels and forms of its arguments
//! (`extract::swift_values`, `SourceIdentityKind::CallArguments`). An overload leaves when an
//! argument cannot be passed to its parameter; what the text does not tell leaves nobody out.

use super::{Ids, Imports, Index, NONE, Outcome, Targets, is_identifier};
use crate::domain::facts::{Ref, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;
use std::borrow::Cow;

/// How well an argument fits: the type itself, or nothing that speaks against it.
const SAME: u8 = 2;
const POSSIBLE: u8 = 1;

/// Values of the standard library and Foundation that are no other type of it.
const STANDARD: [&str; 25] = [
    "Array",
    "ArraySlice",
    "Bool",
    "CGFloat",
    "Character",
    "ClosedRange",
    "Data",
    "Date",
    "Dictionary",
    "Double",
    "Float",
    "Int",
    "Int16",
    "Int32",
    "Int64",
    "Int8",
    "Range",
    "Set",
    "String",
    "Substring",
    "UInt",
    "UInt16",
    "UInt32",
    "UInt64",
    "UInt8",
];

/// Names that stand for any type in the members of a generic type.
const ASSOCIATED: [&str; 6] = [
    "Element",
    "Index",
    "Key",
    "RawValue",
    "SubSequence",
    "Value",
];

/// What is known of an argument.
enum Value<'t> {
    Unknown,
    /// `nil`, `->`, `"`, `1`, `1.5`, `.name`, `.name()`, `[form]` or `[:]`
    Form(&'t str),
    Standard(&'t str),
    Project(Ids),
    /// Any other type as it is written: `[Row]`, `ClosedRange<Int>`
    Written(String),
    /// A value of a type parameter: `BinaryInteger` of `<T: BinaryInteger>`.
    Open(Vec<String>),
}

/// One parameter of a signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Parameter<'t> {
    pub label: &'t str,
    /// The name inside of the function.
    pub name: &'t str,
    /// Empty where a long signature keeps the names alone.
    pub written: &'t str,
    /// It has a default value or takes any number: a call may leave it out.
    open: bool,
    variadic: bool,
}

impl Parameter<'_> {
    /// Whether a call has to give it.
    pub(super) fn required(&self) -> bool {
        !self.open
    }
}

/// An overload that takes the arguments: the type and the fit of each, and how many parameters
/// keep their default.
struct Fitting<'t> {
    symbol: u32,
    arguments: Vec<(&'t str, u8)>,
    left_out: usize,
}

impl Index<'_> {
    /// Whether the labels of a call can name this function or case. What is no function of Swift
    /// or has a cut signature may take any.
    pub(super) fn swift_takes_labels(&self, target: u32, forms: &str) -> bool {
        let Some(candidate) = self.symbols.get(target as usize) else {
            return true;
        };
        if candidate.kind.is_type() || self.file_type(candidate.file) != Some(FileType::Swift) {
            return true;
        }
        let case = candidate.kind == SymKind::Const;
        parameters(self.header(target), &candidate.name, case).is_none_or(|parameters| {
            let labels = forms
                .split(',')
                .filter_map(|form| form.split_once(':'))
                .map(|(label, _)| label);
            let closures = forms
                .split(',')
                .filter_map(|form| form.split_once(':'))
                .map(|(_, form)| form == "->");
            // A closure is no value of a class or of what a protocol asks for.
            assigned(labels, &parameters).is_some_and(|(places, _)| {
                places.iter().zip(closures).all(|(&place, closure)| {
                    let written = parameters[place].written;
                    !closure
                        || self
                            .swift_passes(&Value::Form("->"), written, target)
                            .is_some()
                })
            })
        })
    }

    /// Leaves out the overloads that the arguments exclude; what is left stays inferred.
    pub(super) fn swift_overloads(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        forms: &str,
        targets: &Targets,
    ) -> Option<Outcome> {
        let arguments: Vec<(&str, &str)> = forms
            .split(',')
            .filter_map(|form| form.split_once(':'))
            .collect();
        let values: Vec<Value<'_>> = arguments
            .iter()
            .map(|(_, form)| self.swift_argument(file, imports, reference, form))
            .collect();
        let owner = |symbol: u32| {
            (
                self.symbols[symbol as usize].parent,
                self.owner_name(symbol),
            )
        };
        let favored = |symbol: u32| {
            let signature = &self.symbols[symbol as usize].signature;
            !signature.contains("@_disfavoredOverload")
        };
        let mut kept = Targets::new();
        let mut open: Vec<u32> = targets.iter().map(|&(symbol, _)| symbol).collect();
        // An initializer that calls `self.init` means another one.
        if let Some(scope) = reference.scope.filter(|_| &*reference.name == "init") {
            let own = scope + self.base[file as usize];
            open.retain(|&symbol| symbol != own);
        }
        // Without `await` a call means the one that does not wait, with it the one that does.
        let awaited = forms.starts_with("await,");
        let waits =
            |symbol: &u32| waits(self.header(*symbol), &self.symbols[*symbol as usize].name);
        if open.iter().any(|symbol| waits(symbol) == awaited) {
            open.retain(|symbol| waits(symbol) == awaited);
        }
        while let Some(&first) = open.first() {
            let (group, rest): (Vec<u32>, Vec<u32>) = open
                .iter()
                .partition(|&&symbol| owner(symbol) == owner(first));
            open = rest;
            let mut fitting: Vec<Fitting<'_>> = group
                .iter()
                .filter_map(|&symbol| self.swift_fitting(&arguments, &values, symbol))
                .collect();
            if fitting.iter().any(|one| favored(one.symbol)) {
                fitting.retain(|one| favored(one.symbol));
            }
            let best = fitting.iter().find(|one| {
                fitting
                    .iter()
                    .all(|other| one.symbol == other.symbol || beats(&values, one, other))
            });
            let left: Vec<u32> = match best {
                Some(best) => vec![best.symbol],
                None if fitting.is_empty() => group,
                None => fitting.iter().map(|one| one.symbol).collect(),
            };
            kept.extend(left.iter().map(|&symbol| (symbol, Confidence::Inferred)));
        }
        // An extension of the type is a group of its own here.
        if kept.iter().any(|target| favored(target.0)) {
            kept.retain(|target| favored(target.0));
        }
        (kept.len() < targets.len()).then_some(Outcome::Targets(kept, Confidence::Inferred))
    }

    fn swift_argument<'t>(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        form: &'t str,
    ) -> Value<'t> {
        if let Some(name) = form.strip_prefix('=') {
            return standard(name).map_or(Value::Unknown, Value::Standard);
        }
        let Some(path) = form.strip_prefix('@') else {
            return if form == "?" {
                Value::Unknown
            } else {
                Value::Form(form)
            };
        };
        if let Some(first) = path.strip_suffix('+') {
            // A list, text or number stays one in a sum; an operator of the project gives any type.
            let first = &form[..=first.len()];
            return match self.swift_argument(file, imports, reference, first) {
                Value::Project(_) => Value::Unknown,
                value => value,
            };
        }
        if let Some(made) = path.strip_suffix("()").and_then(standard) {
            return Value::Standard(made);
        }
        // `self` of a static method is the type.
        let in_static = || {
            reference.scope.is_some_and(|scope| {
                let symbol = &self.symbols[(scope + self.base[file as usize]) as usize];
                symbol.signature.contains("static ") || symbol.signature.contains("class func ")
            })
        };
        if path == "self" && in_static() {
            return Value::Unknown;
        }
        if let Some(function) = self.swift_function_parameter(file, reference, path) {
            return Value::Written(function);
        }
        if let Some((types, _)) = self.swift_value_type(file, imports, reference, path) {
            return Value::Project(types);
        }
        // `in range: ClosedRange<Int>`, `rows: [Row]`, `store.end(at: 1)`
        let written = super::chains::indexed_steps(path)
            .and_then(|steps| self.swift_written(file, imports, reference, &steps));
        let Some(value) = written else {
            return Value::Unknown;
        };
        if let Some(bounds) = self.swift_bounds(value.file, value.scope, &value.text)
            && bounds.iter().all(|(bound, _)| standard(bound).is_none())
        {
            return Value::Open(bounds.into_iter().map(|(bound, _)| bound).collect());
        }
        match self.swift_written_types(&value) {
            Some(types) => Value::Project(types),
            None => Value::Written(value.text),
        }
    }

    /// The arguments of a call where a parameter around it that is a function counts as a closure.
    pub(super) fn swift_closures<'t>(
        &self,
        file: u32,
        reference: &Ref,
        forms: &'t str,
    ) -> Cow<'t, str> {
        let function = |form: &str| {
            let (_, path) = form.split_once(":@")?;
            let written = self.swift_function_parameter(file, reference, path)?;
            function_shape(&written).is_some().then_some(())
        };
        if !forms.split(',').any(|form| function(form).is_some()) {
            return Cow::Borrowed(forms);
        }
        let forms = forms.split(',').map(|form| match form.split_once(':') {
            Some((label, _)) if function(form).is_some() => format!("{label}:->"),
            _ => form.to_owned(),
        });
        Cow::Owned(forms.collect::<Vec<_>>().join(","))
    }

    /// The type of a parameter around a call that is a function or takes any number:
    /// `(A, B) throws -> ()`, `[Row]` of `Row...`.
    fn swift_function_parameter(&self, file: u32, reference: &Ref, name: &str) -> Option<String> {
        let around = reference.scope? + self.base[file as usize];
        let symbol = &self.symbols[around as usize];
        let list = parameters(self.header(around), &symbol.name, false)?;
        let mut taken = list.into_iter().filter(|parameter| parameter.name == name);
        let one = taken.next()?;
        // `Row...` is a list inside.
        if one.variadic {
            return Some(format!("[{}]", one.written));
        }
        function_shape(one.written)
            .is_some()
            .then(|| one.written.to_owned())
    }

    /// The function or method above that takes the labels of a call where those of the class itself
    /// do not: `copy(clone: node)` beside an own `copy(with:)`.
    pub(super) fn swift_above(&self, forms: &str, targets: &Targets) -> Targets {
        let mut found = Targets::new();
        for &(target, confidence) in targets {
            let record = &self.symbols[target as usize];
            let mut owners = Ids::new();
            if record.parent != NONE {
                owners.push(record.parent);
            } else {
                let place = (record.file, Some(target - self.base[record.file as usize]));
                owners.extend(self.swift_around(place.0, place.1));
            }
            let above = owners.iter().flat_map(|&owner| self.declaring_types(owner));
            for class in above {
                for member in self.members_direct(class, record.name.as_str()) {
                    if self.swift_takes_labels(member, forms)
                        && !found.iter().any(|&(known, _)| known == member)
                    {
                        found.push((member, confidence));
                    }
                }
                if !found.is_empty() {
                    break;
                }
            }
        }
        found
    }

    /// The requirement of a protocol that a method in an extension of it fills by default: a call
    /// on a value of the protocol runs what the type of the value has.
    pub(super) fn swift_requirement(&self, target: u32) -> Option<u32> {
        let record = &self.symbols[target as usize];
        if record.parent != NONE || !record.kind.is_callable() {
            return None;
        }
        let place = Some(target - self.base[record.file as usize]);
        let around = self.swift_around(record.file, place);
        let &protocol = around.first()?;
        if self.symbols[protocol as usize].kind != SymKind::Iface {
            return None;
        }
        let labels = |method: u32| {
            let name = &self.symbols[method as usize].name;
            let list = parameters(self.header(method), name, false)?;
            Some(
                list.iter()
                    .map(|it| it.label.to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        let own = labels(target)?;
        self.declaring_types(protocol)
            .into_iter()
            .filter(|&above| self.symbols[above as usize].kind == SymKind::Iface)
            .flat_map(|above| {
                let members = self.members_direct(above, record.name.as_str());
                members
                    .into_iter()
                    .filter(move |&member| self.symbols[member as usize].parent == above)
            })
            .find(|&member| labels(member).as_ref() == Some(&own))
    }

    /// The parameters that take the arguments and how each fits; `None` where one cannot.
    fn swift_fitting(
        &self,
        arguments: &[(&str, &str)],
        values: &[Value<'_>],
        symbol: u32,
    ) -> Option<Fitting<'_>> {
        let candidate = &self.symbols[symbol as usize];
        let unseen = || Fitting {
            symbol,
            arguments: vec![("", POSSIBLE); arguments.len()],
            left_out: 0,
        };
        let case = candidate.kind == SymKind::Const;
        let Some(parameters) = parameters(self.header(symbol), &candidate.name, case) else {
            return Some(unseen());
        };
        let (places, left_out) = assigned(arguments.iter().map(|(label, _)| *label), &parameters)?;
        let arguments = places
            .iter()
            .zip(values)
            .map(|(&place, value)| {
                let written = parameters[place].written;
                Some((written, self.swift_passes(value, written, symbol)?))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Fitting {
            symbol,
            arguments,
            left_out,
        })
    }

    /// How a value fits a parameter of the candidate; `None` where it cannot be passed.
    fn swift_passes(&self, value: &Value<'_>, written: &str, candidate: u32) -> Option<u8> {
        let (plain, optional) = plain_type(written);
        if plain.is_empty()
            || matches!(value, Value::Unknown)
            || plain == "Self"
            || self.swift_associated(plain, candidate)
        {
            return Some(POSSIBLE);
        }
        let home = self.symbols[candidate as usize].file;
        let scope = candidate - self.base[home as usize];
        if let Some(bounds) = self.swift_bounds(home, Some(scope), plain) {
            let mut asked = bounds.iter().map(|(bound, _)| bound.as_str());
            return match value {
                // A closure fills no protocol but the ones that every value fills.
                Value::Form("->") => asked
                    .all(|bound| matches!(bound, "Sendable" | "Escapable" | "Copyable"))
                    .then_some(POSSIBLE),
                Value::Open(given) if asked.eq(given.iter().map(String::as_str)) => Some(SAME),
                _ => Some(POSSIBLE),
            };
        }
        let function = plain.contains("->");
        let list = element(plain);
        let dictionary = plain.starts_with('[') && list.is_none();
        let base = plain.split('<').next().unwrap_or(plain);
        let known = standard(base).filter(|_| !function);
        let types: Ids = if function || list.is_some() || dictionary || known.is_some() {
            Ids::new()
        } else {
            self.resolve_type(home, None, Some(scope), base)
                .map(|(types, _)| types)
                .unwrap_or_default()
        };
        let kinds = |wanted: &[SymKind]| {
            types
                .iter()
                .any(|&class| wanted.contains(&self.symbols[class as usize].kind))
        };
        // An alias can stand for a function, an optional or a list.
        let project = !types.is_empty();
        let outside = !function && list.is_none() && !dictionary && known.is_none() && !project;
        if let Value::Open(given) = value {
            // Only its protocols take the value of a type parameter.
            let protocol = kinds(&[SymKind::Iface, SymKind::Alias]);
            let named = given.iter().any(|bound| bound == base);
            let unknown = outside && !CONCRETE.iter().any(|end| base.ends_with(end));
            return (protocol || named || unknown).then_some(POSSIBLE);
        }
        if outside || kinds(&[SymKind::Alias]) {
            return Some(POSSIBLE);
        }
        match value {
            Value::Open(_) => Some(POSSIBLE),
            Value::Unknown => Some(POSSIBLE),
            Value::Form("nil") => optional.then_some(POSSIBLE),
            Value::Form("->") => function.then_some(POSSIBLE),
            // `(A, B) throws -> ()` takes as many values; one that waits is none that does not.
            Value::Written(text) if function && function_shape(text).is_some() => {
                let ((count, waits), (wanted, may_wait)) =
                    (function_shape(text)?, function_shape(written)?);
                if count != wanted || waits && !may_wait {
                    return None;
                }
                Some(if waits == may_wait { SAME } else { POSSIBLE })
            }
            _ if function => None,
            Value::Form("\"") => match known {
                Some("String") => Some(SAME),
                Some("Character" | "Substring") => Some(POSSIBLE),
                _ => project.then_some(POSSIBLE),
            },
            Value::Form(number @ ("1" | "1.5")) => match known {
                Some("Int") if *number == "1" => Some(SAME),
                Some("Double") if *number == "1.5" => Some(SAME),
                Some(name) => (matches!(name, "Double" | "Float" | "CGFloat")
                    || *number == "1" && name.contains("Int"))
                .then_some(POSSIBLE),
                None => project.then_some(POSSIBLE),
            },
            Value::Form("[:]") => (dictionary || kinds(&[SymKind::Struct, SymKind::Class]))
                .then_some(POSSIBLE)
                .or_else(|| (known == Some("Dictionary")).then_some(POSSIBLE)),
            Value::Form(form) if form.starts_with('[') => {
                let inner = &form[1..form.len() - 1];
                if let Some(element) = list {
                    let first = if matches!(inner, "" | "?") || inner.starts_with(['@', '=']) {
                        Value::Unknown
                    } else {
                        Value::Form(inner)
                    };
                    return self.swift_passes(&first, element, candidate).map(|_| SAME);
                }
                // A type of the project can take a list literal, a case cannot.
                (matches!(known, Some("Set" | "ArraySlice"))
                    || kinds(&[SymKind::Struct, SymKind::Class, SymKind::Iface]))
                .then_some(POSSIBLE)
            }
            Value::Form(form) => {
                let member = form.strip_prefix('.')?;
                let name = member.trim_end_matches("()");
                let absent = optional && matches!(name, "none" | "some");
                if name == "init" || absent {
                    return Some(POSSIBLE);
                }
                // `.space(" ")` is no list.
                if let Some(added) = self.swift_adds(plain, name) {
                    return added.then_some(POSSIBLE);
                }
                if known.is_some() {
                    return Some(POSSIBLE);
                }
                let called = member.len() > name.len();
                self.swift_type_members(&types, name)
                    .iter()
                    .any(|&symbol| self.swift_takes_values(symbol, name) == called)
                    .then_some(POSSIBLE)
            }
            Value::Standard(given) => {
                if known == Some(*given) || list.is_some() && *given == "Array" {
                    return Some(SAME);
                }
                // `extension Int: AnyIndex`
                kinds(&[SymKind::Iface]).then_some(POSSIBLE)
            }
            Value::Written(text) => {
                let (given, _) = plain_type(text);
                if let (Some(item), Some(wanted)) = (element(given), list) {
                    return Some(if item == wanted { SAME } else { POSSIBLE });
                }
                if given.starts_with('[') {
                    return if dictionary && element(given).is_none() {
                        Some(SAME)
                    } else {
                        kinds(&[SymKind::Iface]).then_some(POSSIBLE)
                    };
                }
                match standard(given.split('<').next().unwrap_or(given)) {
                    Some(given) => self.swift_passes(&Value::Standard(given), written, candidate),
                    None => Some(POSSIBLE),
                }
            }
            Value::Project(given) => {
                if types.iter().any(|class| given.contains(class)) {
                    return Some(SAME);
                }
                let above = given.iter().any(|&class| {
                    self.symbols[class as usize].kind == SymKind::Alias
                        || self
                            .declaring_types(class)
                            .iter()
                            .any(|parent| types.contains(parent))
                });
                (above || kinds(&[SymKind::Iface])).then_some(POSSIBLE)
            }
        }
    }

    /// Whether a case has values or a member is a function: `.space("a")`, no `.space`.
    pub(super) fn swift_takes_values(&self, symbol: u32, name: &str) -> bool {
        let symbol = &self.symbols[symbol as usize];
        symbol.kind.is_callable()
            || symbol.kind == SymKind::Const
                && (symbol.signature.contains(&format!("{name}("))
                    || symbol.signature.contains(&format!("`{name}`(")))
    }

    /// Whether the standard library says what a name is: `Element` in `extension Substring` or in
    /// a protocol that takes it from `Sequence`.
    pub(super) fn swift_associated(&self, name: &str, candidate: u32) -> bool {
        if !ASSOCIATED.contains(&name) {
            return false;
        }
        let file = self.symbols[candidate as usize].file;
        let local = candidate - self.base[file as usize];
        let around = self.swift_around(file, Some(local));
        let abstracted = around
            .iter()
            .any(|&class| self.symbols[class as usize].kind == SymKind::Iface);
        (abstracted || around.is_empty() && !self.owner_name(candidate).is_empty())
            && self.swift_bounds(file, Some(local), name).is_none()
    }
}

/// How the names of structs and classes of the standard library end that are no protocols.
const CONCRETE: [&str; 4] = ["Pointer", "Data", "Substring", "Range"];

/// Whether `one` fits every argument at least as well and something better. An argument of
/// unknown type tells nothing unless both take the same.
fn beats(values: &[Value<'_>], one: &Fitting<'_>, other: &Fitting<'_>) -> bool {
    let mut better = one.left_out < other.left_out;
    for (value, (ours, theirs)) in values
        .iter()
        .zip(one.arguments.iter().zip(&other.arguments))
    {
        if theirs.0.is_empty() || ours.0.is_empty() {
            return false;
        }
        if matches!(value, Value::Unknown) && ours.0 != theirs.0 || ours.1 < theirs.1 {
            return false;
        }
        better |= ours.1 > theirs.1;
    }
    better
}

/// The number of parameters of a function type and whether it waits: `@escaping (A) async -> B`.
fn function_shape(written: &str) -> Option<(usize, bool)> {
    let mut rest = written.trim();
    while let Some(marked) = rest.strip_prefix('@') {
        let end = marked.find(char::is_whitespace)?;
        rest = marked[end..].trim_start();
    }
    // `((A) -> B)?`
    let whole = rest.trim_end_matches(['?', '!']);
    if whole.len() < rest.len() && whole.starts_with('(') {
        rest = whole.strip_prefix('(')?.strip_suffix(')')?.trim();
    }
    let close = rest
        .starts_with('(')
        .then(|| super::chains::closing(rest.as_bytes(), 0, b'(', b')'))
        .flatten()?;
    let (effects, _) = rest[close + 1..].split_once("->")?;
    let inside = rest[1..close].trim();
    let count = if inside.is_empty() || inside == "Void" {
        0
    } else {
        parts(inside).len()
    };
    Some((
        count,
        effects.split_whitespace().any(|word| word == "async"),
    ))
}

/// Whether a function is declared `async`.
fn waits(signature: &str, name: &str) -> bool {
    let behind = opening(signature, name)
        .and_then(|open| super::chains::closing(signature.as_bytes(), open, b'(', b')'))
        .map_or("", |close| &signature[close + 1..]);
    let effects = behind.split("->").next().unwrap_or(behind);
    effects.split_whitespace().any(|word| word == "async")
}

/// The parameter of each argument in the order of the labels, and how many parameters keep their
/// default; `None` where one without a default gets nothing. `#` is the closure behind the
/// brackets.
fn assigned<'t>(
    labels: impl Iterator<Item = &'t str>,
    parameters: &[Parameter<'_>],
) -> Option<(Vec<usize>, usize)> {
    let mut places: Vec<usize> = Vec::new();
    let (mut next, mut left_out) = (0, 0);
    for label in labels {
        // `show(1, 2, 3)` of `show(_ rows: Int...)`
        if label == "_"
            && let Some(&last) = places.last()
            && parameters[last].variadic
        {
            places.push(last);
            continue;
        }
        if label == "#" {
            // `sheet(shown: true) { }` of `(shown:, onDismiss: (() -> Void)? = nil, content:)`: the
            // next parameter that has to be given; else the next one that takes a closure, or the
            // last one, whose type can be an alias of a function.
            let rest = parameters.get(next..).filter(|rest| !rest.is_empty())?;
            let steps = rest
                .iter()
                .position(Parameter::required)
                .or_else(|| {
                    rest.iter()
                        .position(|parameter| parameter.written.contains("->"))
                })
                .unwrap_or(rest.len() - 1);
            places.push(next + steps);
            left_out += steps;
            next += steps + 1;
            continue;
        }
        loop {
            let parameter = parameters.get(next)?;
            next += 1;
            if parameter.label == label {
                places.push(next - 1);
                break;
            }
            if !parameter.open {
                return None;
            }
            left_out += 1;
        }
    }
    let rest = &parameters[next..];
    rest.iter()
        .all(|parameter| parameter.open)
        .then_some((places, left_out + rest.len()))
}

/// The parameters of `func show(_ row: Row, at name: Name? = nil)` or of the case
/// `show(Row, at: Name)`; `None` for a signature that was cut.
pub(super) fn parameters<'t>(
    signature: &'t str,
    name: &str,
    case: bool,
) -> Option<Vec<Parameter<'t>>> {
    let open = opening(signature, name)?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    let parameters = parts(&signature[open + 1..close]).into_iter().map(|part| {
        let default = default_at(part);
        let part = default.map_or(part, |equals| &part[..equals]).trim_end();
        let (names, written) = match part.split_once(':') {
            Some((names, written)) if names.split_whitespace().all(is_name) => (names, written),
            _ if case => ("_", part),
            _ => (part, ""),
        };
        let written = written.trim();
        Parameter {
            label: names
                .split_whitespace()
                .find(|word| !word.starts_with('@'))
                .unwrap_or("_")
                .trim_matches('`'),
            name: names
                .split_whitespace()
                .next_back()
                .unwrap_or("_")
                .trim_matches('`'),
            written: written.trim_end_matches("..."),
            open: default.is_some() || written.ends_with("..."),
            variadic: written.ends_with("..."),
        }
    });
    Some(parameters.collect())
}

/// Where the parameters of the declaration of `name` begin; `renamed: "show(row:)"` of an
/// attribute in front of it is none.
pub(super) fn opening(signature: &str, name: &str) -> Option<usize> {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    signature.match_indices(name).find_map(|(at, _)| {
        let before = &signature[..at];
        if before.ends_with(word) || before.matches('"').count() % 2 == 1 {
            return None;
        }
        let rest = signature[at + name.len()..].trim_start_matches(['`', '?', '!']);
        let start = signature.len() - rest.len();
        match rest.chars().next()? {
            '(' => Some(start),
            '<' => Some(start + rest.find('(')?),
            _ => None,
        }
    })
}

/// Where the default value of a parameter begins: the `=` of `row: Int = 1` and `row: Int=1`,
/// outside of brackets and strings and no part of `==`, `<=`, `>=` or `!=`.
fn default_at(parameter: &str) -> Option<usize> {
    let (mut depth, mut before, mut quoted) = (0_i32, ' ', false);
    let mut chars = parameter.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let next = chars.peek().map(|&(_, next)| next);
        match ch {
            '"' if before != '\\' => quoted = !quoted,
            _ if quoted => {}
            '(' | '<' | '[' | '{' => depth += 1,
            '>' if before == '-' => {}
            ')' | '>' | ']' | '}' => depth -= 1,
            '=' if depth == 0 && next != Some('=') && !matches!(before, '=' | '<' | '>' | '!') => {
                return Some(at);
            }
            _ => {}
        }
        before = ch;
    }
    None
}

fn is_name(word: &str) -> bool {
    word.starts_with('@') || is_identifier(word.trim_matches('`'))
}

/// The parts between top-level commas; the arrow of `(Row) -> Void` closes no bracket.
fn parts(list: &str) -> Vec<&str> {
    let (mut depth, mut start, mut before, mut quoted) = (0_i32, 0, ' ', false);
    let mut parts = Vec::new();
    for (at, ch) in list.char_indices() {
        match ch {
            '"' if before != '\\' => quoted = !quoted,
            _ if quoted => {}
            '(' | '<' | '[' | '{' => depth += 1,
            '>' if before == '-' => {}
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

/// `Row` of `inout Row?`, and whether it is optional.
pub(super) fn plain_type(written: &str) -> (&str, bool) {
    let mut text = written.trim();
    loop {
        let rest = [
            "inout ",
            "some ",
            "any ",
            "borrowing ",
            "consuming ",
            "__owned ",
        ]
        .iter()
        .find_map(|word| text.strip_prefix(word))
        .or_else(|| {
            let (word, rest) = text.split_once(' ')?;
            word.starts_with('@').then_some(rest)
        });
        match rest {
            Some(rest) => text = rest.trim_start(),
            None => break,
        }
    }
    let plain = text.trim_end_matches(['?', '!']);
    (plain, plain.len() < text.len())
}

/// `Row` of `[Row]`, `Array<Row>`; nothing for a dictionary.
pub(super) fn element(plain: &str) -> Option<&str> {
    if let Some(inner) = plain
        .strip_prefix("Array<")
        .and_then(|rest| rest.strip_suffix('>'))
    {
        return Some(inner.trim());
    }
    let inner = plain.strip_prefix('[')?.strip_suffix(']')?;
    let mut depth = 0_i32;
    for ch in inner.chars() {
        match ch {
            '[' | '(' | '<' => depth += 1,
            ']' | ')' | '>' => depth -= 1,
            ':' if depth == 0 => return None,
            _ => {}
        }
    }
    Some(inner.trim())
}

/// The name of a type of the standard library in the one spelling used here.
fn standard(name: &str) -> Option<&'static str> {
    let name = match name {
        "CountableRange" => "Range",
        "CountableClosedRange" => "ClosedRange",
        _ => name,
    };
    STANDARD
        .binary_search(&name)
        .ok()
        .map(|place| STANDARD[place])
}

/// `T: Row, E` of `func show<T: Row, E>(`.
pub(super) fn type_variables<'t>(signature: &'t str, name: &str) -> &'t str {
    let Some(open) = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        // `init?<T>(..)`
        .map(|at| at + usize::from(signature[at..].starts_with(['?', '!'])))
        .find(|&at| signature[at..].starts_with('<'))
    else {
        return "";
    };
    super::chains::closing(signature.as_bytes(), open, b'<', b'>')
        .map_or("", |close| &signature[open + 1..close])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_types_are_sorted() {
        assert!(STANDARD.is_sorted());
        assert_eq!(standard("CountableRange"), Some("Range"));
        assert_eq!(standard("Row"), None);
    }

    #[test]
    fn arguments_go_to_parameters_by_label_and_default() {
        let find = "func find(of type: Kind, in range: Range<Int>, if matches: (Row, Int) -> Bool = { _ in true }, _ rest: Int...) -> Int?";
        let found = parameters(find, "find", false).unwrap_or_default();
        let labels: Vec<&str> = found.iter().map(|parameter| parameter.label).collect();
        assert_eq!(labels, ["of", "in", "if", "_"]);
        assert_eq!(found[2].written, "(Row, Int) -> Bool");
        for (labels, expected) in [
            (&["of", "in"][..], Some((vec![0, 1], 2))),
            (&["of", "in", "#"], Some((vec![0, 1, 2], 1))),
            (&["of", "in", "_", "_"], Some((vec![0, 1, 3, 3], 1))),
            (&["of"], None),
            (&["in", "of"], None),
        ] {
            assert_eq!(
                assigned(labels.iter().copied(), &found),
                expected,
                "{labels:?}"
            );
        }
        let handler =
            "func load(from: Int, then: Handler? = nil, @Late more: Int = 1, last: Handler? = nil)";
        let found = parameters(handler, "load", false).unwrap_or_default();
        assert_eq!(
            assigned(["from", "#"].into_iter(), &found),
            Some((vec![0, 3], 2))
        );
        assert_eq!(assigned(["other", "#"].into_iter(), &found), None);
        let renamed = "@available(*, renamed: \"init(row:)\") public init(_ row: Row)";
        let found = parameters(renamed, "init", false).unwrap_or_default();
        assert_eq!(assigned(["_"].into_iter(), &found), Some((vec![0], 0)));
        let sheet = "func sheet(shown: Bool, onDismiss: (() -> Void)? = nil, content: () -> Row)";
        let found = parameters(sheet, "sheet", false).unwrap_or_default();
        assert_eq!(
            assigned(["shown", "#"].into_iter(), &found),
            Some((vec![0, 2], 1))
        );
        let tight = "func tight(row: Int=1, by: (Int) -> Bool={ $0 == 1 }, at: Int)";
        let found = parameters(tight, "tight", false).unwrap_or_default();
        assert_eq!(found[1].written, "(Int) -> Bool");
        assert_eq!(assigned(["at"].into_iter(), &found), Some((vec![2], 2)));
        assert_eq!(default_at("row: Row<Int> = a == b"), Some(14));
        assert_eq!(default_at("where: a == b"), None);
        let case = parameters("case `is`(Row, by: Int)", "is", true).unwrap_or_default();
        let read: Vec<(&str, &str)> = case.iter().map(|one| (one.label, one.written)).collect();
        assert_eq!(read, [("_", "Row"), ("by", "Int")]);
    }

    #[test]
    fn types_lose_what_stands_around_them() {
        assert_eq!(plain_type("@escaping inout Row?"), ("Row", true));
        assert_eq!(element("[Row]"), Some("Row"));
        assert_eq!(element("Array<[Int: Row]>"), Some("[Int: Row]"));
        assert_eq!(element("[Int: Row]"), None);
    }
}
