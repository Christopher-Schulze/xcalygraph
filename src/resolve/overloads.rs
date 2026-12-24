//! Which overloads a Java call can mean by its arguments (`SourceIdentityKind::CallArguments`).
//! An overload leaves when one argument cannot be passed to its parameter by the rules of the
//! language; what the text does not tell leaves nobody out.

use super::{Imports, Index, NONE, Outcome, Targets};
use crate::domain::facts::{self, Facts, Ref, SourceIdentityKind, SymKind};
use crate::domain::graph::Confidence;
use crate::domain::hash::FastMap;

/// Forms of the arguments per byte of the call.
pub(super) type CallArguments<'f> = FastMap<u32, &'f str>;

pub(super) fn call_arguments(facts: &Facts) -> CallArguments<'_> {
    facts
        .source_identity(SourceIdentityKind::CallArguments, 0)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (byte, forms) = line.split_once('\t')?;
            Some((byte.parse().ok()?, forms))
        })
        .collect()
}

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
const FINAL: [&str; 11] = [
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
];

/// Interfaces of final classes of the platform that parameters name.
const INTERFACES: [(&str, &[&str]); 3] = [
    (
        "String",
        &["CharSequence", "Comparable", "Serializable", "Object"],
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
        let arguments: Vec<Argument<'_>> = forms
            .split(',')
            .map(|form| self.argument(file, imports, reference, form))
            .collect();
        if arguments
            .iter()
            .all(|argument| *argument == Argument::Unknown)
        {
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
                .filter_map(|&symbol| {
                    self.fit(file, imports, reference, &arguments, symbol)
                        .map(|fit| (symbol, fit))
                })
                .collect();
            // The most specific one fits every argument at least as well as each other. Of an
            // unknown argument nothing is learned unless both take the same type.
            let beats = |ours: &[Fit<'_>], theirs: &[Fit<'_>]| {
                !theirs.iter().any(|theirs| theirs.0 == UNSEEN)
                    && ours
                        .iter()
                        .zip(theirs)
                        .any(|(ours, theirs)| ours.0 > theirs.0)
                    && arguments.iter().zip(ours.iter().zip(theirs)).all(
                        |(argument, (ours, theirs))| match argument {
                            Argument::Type(_) => ours.0 >= theirs.0,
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
        let single = kept.len() == 1 && owners == 1;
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

    /// Whether a method takes this many arguments.
    pub(super) fn takes(&self, symbol: u32, arity: u8) -> bool {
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
                        .fit(file, imports, reference, &arguments, symbol)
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
        let mut parts = path.split('.');
        let first = parts.next().unwrap_or_default();
        let mut found = if first == "this" {
            own.map(|class| self.symbols[class as usize].name.as_str())
        } else if first.ends_with("()") {
            own.and_then(|class| self.part_type(class, first))
        } else {
            self.binding(file, reference.scope, first, reference.line, reference.byte)
                .filter(|binding| binding.declared)
                .map(|binding| binding.type_name.as_str())
                .or_else(|| self.field_type(own?, first))
                // `Color.RED`, `Rows.of(1)`
                .or_else(|| self.types_by_name.get(first).map(|_| first))
                .or_else(|| {
                    let class = self.constant_class(file, imports, reference, first)?;
                    Some(self.symbols[class as usize].name.as_str())
                })
        };
        for part in parts {
            found = found.and_then(
                |name| match self.types_by_name.get(simple(name))?.as_slice() {
                    [only] => self.part_type(*only, part),
                    _ => None,
                },
            );
        }
        match found.map(simple) {
            Some(name) if !name.is_empty() && !is_variable(name) => Argument::Type(name),
            _ => Argument::Unknown,
        }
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
                return Some(name);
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
        symbol: u32,
    ) -> Option<Vec<Fit<'_>>> {
        let candidate = &self.symbols[symbol as usize];
        let Some(parameters) = parameters(&candidate.signature, &candidate.name) else {
            return Some(vec![
                (UNSEEN, candidate.signature.as_str());
                arguments.len()
            ]);
        };
        let variables = type_variables(&candidate.signature);
        let passes = |argument, parameter| {
            self.passes(
                file, imports, reference, argument, parameter, symbol, &variables,
            )
        };
        let last = *parameters.last()?;
        arguments
            .iter()
            .enumerate()
            .map(|(at, argument)| match parameters.get(at) {
                Some(parameter) if !parameter.ends_with("...") => {
                    Some((passes(argument, parameter)?, *parameter))
                }
                // Each further argument is an element, a single one may be the array.
                _ if last.ends_with("...") => {
                    let element = last.trim_end_matches("...");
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
                    || parameter.ends_with("[]");
                return (!value).then_some(POSSIBLE);
            }
            Argument::Type(name) => *name,
        };
        if given == parameter {
            return Some(SAME);
        }
        if parameter == "Object" || open {
            return Some(POSSIBLE);
        }
        if let Some((plain, boxed)) = primitive(given) {
            let wider: &[&str] = match *plain {
                "byte" => &["short", "int", "long", "float", "double"],
                "short" | "char" => &["int", "long", "float", "double"],
                "int" => &["long", "float", "double"],
                "long" => &["float", "double"],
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
            for name in stated_parents(&self.symbols[class as usize].signature) {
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

/// `T`, `E1`: a type parameter, not a class.
fn is_variable(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(char::is_uppercase) && chars.all(|ch| ch.is_ascii_digit())
}

/// The last part of a qualified name.
fn simple(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Splits at commas outside `<...>` and brackets.
fn split_list(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_i32;
    let mut start = 0;
    for (at, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' | ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts.retain(|part| !part.is_empty());
    parts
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
    split_list(&signature[open + 1..close?])
        .into_iter()
        .map(parameter_type)
        .collect()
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
