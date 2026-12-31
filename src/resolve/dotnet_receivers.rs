//! What stands in front of the dot of an extension method of C#. A receiver becomes a type above
//! its own and nothing else: neither `int` a `long` nor `DateTime` a `DateTime?`.

use std::rc::Rc;

use super::flow::{class_of, element};
use super::overloads::{self, csharp_variables, parameter_list, written_type};
use super::{Confidence, Ids, Imports, Index, NONE, Outcome, SymKind, Targets, facts};
use crate::domain::facts::{Binding, Ref};
use crate::domain::name::Name;
use crate::domain::type_text::{head, parts};
use crate::extract::call_arguments::csharp_type;

/// Types of .NET with nothing above them that an extension names, but `object`.
const VALUES: [&str; 37] = [
    "BigInteger",
    "CancellationToken",
    "CultureInfo",
    "DateOnly",
    "DateTime",
    "DateTimeOffset",
    "DayOfWeek",
    "Encoding",
    "Guid",
    "Memory",
    "ReadOnlyMemory",
    "ReadOnlySpan",
    "Regex",
    "Span",
    "StringBuilder",
    "TimeOnly",
    "TimeSpan",
    "Type",
    "Uri",
    "Version",
    "boolean",
    "byte",
    "char",
    "decimal",
    "double",
    "float",
    "int",
    "long",
    "nint",
    "nuint",
    "sbyte",
    "short",
    "uint",
    "ulong",
    "ushort",
    "Half",
    "Index",
];

/// Lists of .NET with what stands above them.
const LISTS: [(&str, &[&str]); 17] = [
    ("IEnumerable", &[]),
    ("ICollection", &["IEnumerable"]),
    ("IReadOnlyCollection", &["IEnumerable"]),
    ("IList", &["ICollection", "IEnumerable"]),
    ("IReadOnlyList", &["IReadOnlyCollection", "IEnumerable"]),
    ("ISet", &["ICollection", "IEnumerable"]),
    ("IReadOnlySet", &["IReadOnlyCollection", "IEnumerable"]),
    ("IDictionary", &["ICollection", "IEnumerable"]),
    (
        "IReadOnlyDictionary",
        &["IReadOnlyCollection", "IEnumerable"],
    ),
    ("IOrderedEnumerable", &["IEnumerable"]),
    ("IQueryable", &["IEnumerable"]),
    (
        "List",
        &[
            "IList",
            "ICollection",
            "IEnumerable",
            "IReadOnlyList",
            "IReadOnlyCollection",
        ],
    ),
    (
        "HashSet",
        &[
            "ISet",
            "IReadOnlySet",
            "ICollection",
            "IReadOnlyCollection",
            "IEnumerable",
        ],
    ),
    (
        "Dictionary",
        &[
            "IDictionary",
            "IReadOnlyDictionary",
            "ICollection",
            "IReadOnlyCollection",
            "IEnumerable",
        ],
    ),
    (
        "Queue",
        &["ICollection", "IReadOnlyCollection", "IEnumerable"],
    ),
    (
        "Stack",
        &["ICollection", "IReadOnlyCollection", "IEnumerable"],
    ),
    ("String", &["IEnumerable"]),
];

/// What an array becomes, with its items as the type argument.
const ARRAY: [&str; 6] = [
    "Array",
    "ICollection",
    "IEnumerable",
    "IList",
    "IReadOnlyCollection",
    "IReadOnlyList",
];

fn above_list(name: &str) -> Option<&'static [&'static str]> {
    LISTS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, above)| *above)
}

/// Whether the name is of a type of .NET whose place among the others is known.
fn is_known(name: &str) -> bool {
    VALUES.contains(&name) || above_list(name).is_some() || name == "Enum" || name == "Array"
}

/// Whether two item types can be the same or one above the other.
fn can_agree(given: &str, wanted: &str) -> bool {
    let (given, wanted) = (csharp_type(given), csharp_type(wanted));
    if given == wanted || given == "?" || wanted == "?" || wanted == "Object" {
        return true;
    }
    !VALUES.contains(&given) && !VALUES.contains(&wanted) && given != "String"
}

/// The extensions that take a value for sure, and those that may.
#[derive(Default)]
pub(super) struct Received {
    kept: Ids,
    open: Ids,
}

/// A name, the value in front of it and whether that can be nothing.
pub(super) type Asked = (Name, String, Option<bool>);

impl Index<'_> {
    /// The extensions of a name that a file sees.
    pub(super) fn extensions_named(&self, file: u32, imports: &Imports, name: &str) -> Ids {
        let own = self.module_of(file);
        let named = self.by_name.get(name).into_iter().flatten().copied();
        named
            .filter(|&candidate| {
                let symbol = &self.symbols[candidate as usize];
                let module = self.module_of(symbol.file);
                symbol.kind == SymKind::Method
                    && symbol.signature.contains("(this ")
                    && (module == own
                        || imports.globs.contains(&module)
                        || imports.modules.contains(&module))
            })
            .collect()
    }

    /// The extensions of a call whose first parameter takes the value in front of the dot. Nothing
    /// where that value has no known type, or where the call is none of an extension.
    pub(super) fn receiving_extensions(
        &self,
        (file, imports, reference): (u32, &Imports, &Ref),
        before: Option<u32>,
        outcome: &Outcome,
    ) -> Option<Outcome> {
        // `Level.High.Show()` of `Show(this Enum value)`: no name led to the method before.
        let none = Targets::new();
        let targets = match outcome {
            Outcome::Targets(targets, _) => targets,
            _ => &none,
        };
        let qualifier = reference.qualifier.as_deref()?;
        let added = |&(method, _): &(u32, Confidence)| {
            self.symbols[method as usize].signature.contains("(this ")
                && !self.names_class_of(reference, method)
        };
        if !targets.iter().all(added) {
            return None;
        }
        let value = self
            .flow_receiver(file, imports, reference, before)
            .or_else(|| self.plain_receiver(file, imports, reference, qualifier))?;
        let nullable = if qualifier.starts_with('(') {
            Some(self.receiver_is_optional(file, imports, reference, qualifier))
        } else {
            self.is_nullable(file, reference, qualifier)
        };
        let received = self.received((file, imports), &reference.name, value, nullable)?;
        let mut kept = received.kept.clone();
        // What may take the value counts only where a name led to it.
        let open = received.open.iter().copied();
        let open = open.filter(|open| targets.iter().any(|(target, _)| target == open));
        kept.extend(open);
        let certain = kept.len() == received.kept.len();
        if kept.is_empty() {
            return (!targets.is_empty()).then_some(Outcome::Unresolved);
        }
        let same = |&(target, _): &(u32, Confidence)| kept.contains(&target);
        if !certain && kept.len() == targets.len() && targets.iter().all(same) {
            return None;
        }
        let confidence = if certain && kept.len() == 1 {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        let targets: Targets = kept.iter().map(|&method| (method, confidence)).collect();
        Some(Outcome::Targets(targets, confidence))
    }

    /// The extensions of a name that take a value, looked up once for each file; nothing where the
    /// file sees none.
    fn received(
        &self,
        (file, imports): (u32, &Imports),
        name: &Name,
        value: String,
        nullable: Option<bool>,
    ) -> Option<Rc<Received>> {
        let place = (*name, value, nullable);
        if let Some(known) = super::flow::received(&place) {
            return Some(known);
        }
        let value = place.1.as_str();
        let named = class_of(value).map_or(head(value), |class| {
            self.symbols[class as usize].name.as_str()
        });
        let candidates = self.extensions_named(file, imports, name);
        if candidates.is_empty() {
            return None;
        }
        let mut received = Received::default();
        let mut identical = false;
        for method in candidates {
            match self.receives(value, nullable, method) {
                Some(true) => {
                    let signature = &self.symbols[method as usize].signature;
                    let extended = super::dotnet::extended_type(signature).map(csharp_type);
                    identical |= extended.and_then(|it| it.strip_prefix('I')) == Some(named);
                    identical |= extended == Some(csharp_type(named));
                    received.kept.push(method);
                }
                Some(false) => {}
                None => received.open.push(method),
            }
        }
        // Nothing comes before the type of the value itself.
        if identical {
            received.open.clear();
        }
        let received = Rc::new(received);
        super::flow::keep_received(place, Rc::clone(&received));
        Some(received)
    }

    /// `int` of `3.Humanize()` and `String` of `"a".Humanize()`.
    fn plain_receiver(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> Option<String> {
        self.receiver_name(file, imports, reference, qualifier)
            .filter(|name| is_known(name.trim_end_matches("[]")))
            .map(str::to_owned)
    }

    /// Whether the value of a name is declared as `int?`; nothing where no name is in front.
    fn is_nullable(&self, file: u32, reference: &Ref, qualifier: &str) -> Option<bool> {
        let binding: &Binding = self.binding(
            file,
            reference.scope,
            qualifier,
            reference.line,
            reference.byte,
        )?;
        let kept = self.written_local(file, binding);
        let written = kept.as_deref().unwrap_or(&binding.type_name);
        (binding.declared && !written.starts_with(facts::CHAIN_QUALIFIER_PREFIX))
            .then(|| written.ends_with('?'))
    }

    /// Whether an extension takes a value of a type as its receiver; nothing where the types say
    /// too little.
    fn receives(&self, value: &str, nullable: Option<bool>, method: u32) -> Option<bool> {
        let record = &self.symbols[method as usize];
        let header = self.header(method);
        let first = *parameter_list(header, &record.name, false)?.first()?;
        let written = written_type(first.strip_prefix("this ")?, false);
        let (wanted, optional) = match written.strip_suffix('?') {
            Some(plain) => (plain.trim_end(), true),
            None => (written, false),
        };
        if value == "?" || value.is_empty() {
            return None;
        }
        let own = csharp_variables(header, &record.name);
        let value_head = csharp_type(head(value));
        let class = class_of(value);
        let is_value = self.is_value(value_head.trim_start_matches('#'), class.unwrap_or(NONE));
        if is_value == Some(true) && optional != nullable.unwrap_or(false) {
            return Some(false);
        }
        if own.contains(&wanted) {
            return self.meets_bounds(value, header, wanted);
        }
        if csharp_type(wanted) == "Object" {
            return Some(true);
        }
        let home = (record.file, Some(method - self.base[record.file as usize]));
        let variables = own.iter().map(|&name| (name, "?".to_owned())).collect();
        let wanted = self.flow_type(home, wanted, &variables, 0)?;
        let wanted_head = csharp_type(head(&wanted));
        if let Some(item) = value.strip_suffix("[]") {
            if let Some(wanted) = wanted.strip_suffix("[]") {
                return Some(can_agree(head(item), head(wanted)));
            }
            if ARRAY.contains(&wanted_head) {
                let (_, arguments) = parts(&wanted);
                let fits = |wanted: &&str| can_agree(head(item), head(wanted));
                return Some(arguments.first().is_none_or(fits));
            }
            return Some(false);
        }
        let above = self.flow_above(value);
        let same = |given: &&String| csharp_type(head(given)) == wanted_head;
        if let Some(given) = above.iter().find(same) {
            let (given, wanted) = (parts(given).1, parts(&wanted).1);
            let agree = given
                .iter()
                .zip(&wanted)
                .all(|(given, wanted)| can_agree(head(given), head(wanted)));
            let unknown = given.is_empty() || wanted.is_empty();
            return Some(agree && (unknown || given.len() == wanted.len()));
        }
        // What stands above the types of the platform among them.
        let outside: Vec<&str> = above
            .iter()
            .filter(|above| class_of(above).is_none())
            .map(|above| csharp_type(head(above)))
            .collect();
        let listed = |name: &&str| above_list(name).is_some_and(|it| it.contains(&wanted_head));
        if outside.iter().any(listed) {
            let item = above.iter().find_map(|above| element(above));
            let (_, arguments) = parts(&wanted);
            let fits =
                |item: String| arguments.len() != 1 || can_agree(head(&item), head(arguments[0]));
            return Some(item.is_none_or(fits));
        }
        if wanted_head == "Enum" && class.is_some() {
            let class = class.unwrap_or(NONE);
            return Some(self.symbols[class as usize].kind == SymKind::Enum);
        }
        // Everything above a class of the project is written down, and nothing of it stands above
        // a type of the platform.
        if class_of(&wanted).is_some() {
            return (class.is_some() || is_known(value_head)).then_some(false);
        }
        // `ServiceCollection` is an `IServiceCollection`.
        if outside
            .iter()
            .any(|name| wanted_head.strip_prefix('I') == Some(name))
        {
            return Some(true);
        }
        let known = outside.iter().all(|name| is_known(name));
        if known && (is_known(wanted_head) || wanted.ends_with("[]")) {
            return Some(false);
        }
        (class.is_some() && VALUES.contains(&wanted_head)).then_some(false)
    }

    /// Whether the type arguments that a call states are what the method asks for: `Parse<Level>()`
    /// of an enum is no `Parse<T>() where T : IRow`.
    pub(super) fn takes_types(
        &self,
        (file, reference): (u32, &Ref),
        forms: &str,
        method: u32,
    ) -> bool {
        let header = self.header(method);
        let Some((types, _)) = overloads::stated_types(forms) else {
            return true;
        };
        let own = csharp_variables(header, &self.symbols[method as usize].name);
        let stated: Vec<&str> = types.split(' ').skip(1).collect();
        if stated.len() != own.len() || !header.contains(" where ") {
            return true;
        }
        own.iter().zip(stated).all(|(variable, written)| {
            if let Some(known) = self.bounds_of(file, reference.scope, written) {
                let asked = overloads::constraints(header);
                let asked = asked.iter().filter(|(name, _)| name == variable);
                return asked.flat_map(|(_, bounds)| bounds).all(|bound| {
                    let name = |bound: &str| {
                        overloads::simple(head(bound))
                            .trim_end_matches('?')
                            .to_owned()
                    };
                    // `where T : struct` at the call says nothing about an interface; what the
                    // project declares can stand above a bound of its own.
                    matches!(*bound, "class" | "class?" | "notnull" | "new()")
                        || known.iter().any(|known| {
                            name(known) == name(bound)
                                || !matches!(*known, "struct" | "unmanaged" | "Enum")
                        })
                });
            }
            self.flow_type((file, reference.scope), written, &Vec::new(), 0)
                .is_none_or(|value| self.meets_bounds(&value, header, variable) != Some(false))
        })
    }

    /// What `where` asks of a type parameter around a place; nothing for any other name.
    fn bounds_of(&self, file: u32, scope: Option<u32>, name: &str) -> Option<Vec<&str>> {
        let mut around = scope.map(|scope| scope + self.base[file as usize]);
        while let Some(place) = around {
            let symbol = &self.symbols[place as usize];
            let header = self.header(place);
            if csharp_variables(header, &symbol.name).contains(&name) {
                let known = overloads::constraints(header);
                let known = known.into_iter().filter(|(variable, _)| *variable == name);
                return Some(known.flat_map(|(_, bounds)| bounds).collect());
            }
            around = (symbol.parent != NONE).then_some(symbol.parent);
        }
        None
    }

    /// Whether a value is what `where T : struct, IRow` asks for.
    fn meets_bounds(&self, value: &str, header: &str, variable: &str) -> Option<bool> {
        let bounds = overloads::constraints(header);
        let Some((_, bounds)) = bounds.iter().find(|(name, _)| *name == variable) else {
            return Some(true);
        };
        let class = class_of(value).unwrap_or(NONE);
        let is_value = self.is_value(csharp_type(head(value)).trim_start_matches('#'), class);
        let mut sure = true;
        for bound in bounds {
            let met = match *bound {
                "struct" | "unmanaged" => is_value,
                "class" | "class?" => is_value.map(|value| !value),
                "Enum" | "System.Enum" => (class != NONE || is_known(csharp_type(head(value))))
                    .then(|| class != NONE && self.symbols[class as usize].kind == SymKind::Enum),
                "new()" | "notnull" => Some(true),
                bound => {
                    let name = csharp_type(overloads::simple(head(bound)));
                    let above = self.flow_above(value);
                    let is = |above: &String| match class_of(above) {
                        Some(class) => *self.symbols[class as usize].name == *name,
                        None => csharp_type(head(above)) == name,
                    };
                    // Nothing outside the project stands above it unseen.
                    let whole = above.iter().all(|above| class_of(above).is_some());
                    let own = class != NONE && (whole || self.types_by_name.contains_key(name));
                    if above.iter().any(is) {
                        Some(true)
                    } else {
                        own.then_some(false)
                    }
                }
            };
            match met {
                Some(false) => return Some(false),
                Some(true) => {}
                None => sure = false,
            }
        }
        sure.then_some(true)
    }
}

/// What members of the types of .NET give whose results decide between extensions.
pub(super) fn member(head: &str, name: &str) -> Option<&'static str> {
    Some(match (head, name) {
        (
            "TimeSpan",
            "FromDays" | "FromHours" | "FromMinutes" | "FromSeconds" | "FromMilliseconds"
            | "FromMicroseconds" | "FromTicks" | "Zero" | "MaxValue" | "MinValue" | "Add"
            | "Subtract" | "Negate" | "Duration" | "Parse" | "ParseExact",
        )
        | ("DateTime" | "DateTimeOffset", "TimeOfDay")
        | ("DateTimeOffset", "Offset")
        | ("Stopwatch", "Elapsed" | "GetElapsedTime")
        | ("TimeOnly", "ToTimeSpan") => "TimeSpan",
        (
            "DateTime",
            "Now" | "UtcNow" | "Today" | "MaxValue" | "MinValue" | "UnixEpoch" | "Date" | "Parse"
            | "ParseExact" | "SpecifyKind" | "FromBinary" | "FromFileTime" | "ToUniversalTime"
            | "ToLocalTime",
        )
        | ("DateTimeOffset", "DateTime" | "UtcDateTime" | "LocalDateTime" | "Date")
        | ("DateOnly", "ToDateTime") => "DateTime",
        (
            "DateTimeOffset",
            "Now"
            | "UtcNow"
            | "MaxValue"
            | "MinValue"
            | "UnixEpoch"
            | "Parse"
            | "ParseExact"
            | "ToUniversalTime"
            | "ToLocalTime"
            | "ToOffset"
            | "FromUnixTimeSeconds"
            | "FromUnixTimeMilliseconds",
        ) => "DateTimeOffset",
        ("DateTime", _) if name.starts_with("Add") => "DateTime",
        ("DateTimeOffset", _) if name.starts_with("Add") => "DateTimeOffset",
        ("DateOnly", "FromDateTime" | "FromDayNumber" | "Parse" | "MaxValue" | "MinValue") => {
            "DateOnly"
        }
        ("DateOnly", _) if name.starts_with("Add") => "DateOnly",
        ("TimeOnly", "FromDateTime" | "FromTimeSpan" | "Parse" | "MaxValue" | "MinValue") => {
            "TimeOnly"
        }
        ("TimeOnly", _) if name.starts_with("Add") => "TimeOnly",
        ("Guid", "NewGuid" | "Empty" | "Parse" | "CreateVersion7") => "Guid",
        ("CultureInfo", "InvariantCulture" | "CurrentCulture" | "CurrentUICulture") => {
            "CultureInfo"
        }
        ("CultureInfo", "GetCultureInfo") => "CultureInfo",
        ("Encoding", "UTF8" | "ASCII" | "Unicode" | "UTF32" | "Default" | "Latin1") => "Encoding",
        ("Encoding", "GetEncoding") => "Encoding",
        ("Encoding", "GetBytes" | "GetPreamble") | ("File", "ReadAllBytes") => "byte[]",
        ("Encoding", "GetString") | ("File", "ReadAllText") => "string",
        ("MemoryStream", "ToArray" | "GetBuffer") => "byte[]",
        ("CancellationToken", "None") | ("CancellationTokenSource", "Token") => "CancellationToken",
        ("String" | "string", "Empty") => "string",
        ("String" | "string", "Split") => "string[]",
        ("String" | "string", "ToCharArray") => "char[]",
        ("StringWriter" | "StringBuilder", "ToString") => "string",
        _ => return None,
    })
}
