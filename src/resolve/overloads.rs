//! Which overloads a call of Java, C#, Kotlin, Scala or Groovy can mean by its arguments (`SourceIdentityKind::CallArguments`).
//! An overload leaves when one argument cannot be passed to its parameter by the rules of the
//! language; what the text does not tell leaves nobody out.

use super::{Ids, Imports, Index, NONE, Outcome, Target, Targets, split_list};
use crate::domain::facts::{self, Ref, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;
use crate::extract::call_arguments::{
    csharp_receiver, csharp_type, is_delegate, jvm_type, kotlin_form, number_type,
};

thread_local! {
    /// The parameters of a method of Java by number, and whether the last takes any number.
    static LISTS: std::cell::RefCell<super::known::Declared<Option<(usize, bool)>>> =
        std::cell::RefCell::default();
}

/// What is known of an argument.
#[derive(Clone, Copy, PartialEq)]
enum Argument<'t> {
    Unknown,
    Null,
    /// `[first, second]` of C#.
    Items,
    /// A lambda, with the number of its parameters, or a method reference.
    Function(Option<usize>),
    /// The name of a type, and the class of the project behind it where one is known. `#5` is a
    /// number of C# or Kotlin with its value.
    Type(&'t str, u32),
    /// A number or `struct` of C# that can be nothing: `int? count`.
    Nullable(&'t str, u32),
}

/// A type by its name and its class of the project, `NONE` for one of the platform. `int?` of C#
/// keeps its mark where it is a field or a result.
type Held<'t> = (&'t str, u32);

/// An overload that takes the arguments.
struct Taking<'t> {
    symbol: u32,
    fits: Vec<Fit<'t>>,
    /// The written type of the parameter of each argument, with its type arguments.
    types: Vec<&'t str>,
    /// The type parameters of the method itself.
    variables: Vec<&'t str>,
    /// A parameter goes without an argument: an optional one or an empty list.
    spare: bool,
    /// How near an extension of C# is to its receiver: 2 for the type itself or a type parameter,
    /// 1 for a type above it, 0 for no extension and an unknown receiver.
    receiver: u8,
}

impl Taking<'_> {
    /// Whether the type of a parameter names a type parameter of the method.
    fn is_open(&self, at: usize) -> bool {
        self.types
            .get(at)
            .is_some_and(|written| type_words(written).any(|word| self.variables.contains(&word)))
    }

    /// Whether two overloads take the same type for an argument: `List<Row>` is no `List<Cell>`,
    /// a type parameter can be either.
    fn same_type(&self, other: &Self, at: usize) -> bool {
        match (self.types.get(at), other.types.get(at)) {
            (Some(ours), Some(theirs)) => {
                // `Row` is no `Row[]`, `int` no `int?`.
                let signs = |written: &str| written.matches(['[', ']', '?', '<', '>', ',']).count();
                if signs(ours) != signs(theirs) {
                    return false;
                }
                let (mut left, mut right) = (type_words(ours), type_words(theirs));
                loop {
                    match (left.next(), right.next()) {
                        (None, None) => return true,
                        (Some(one), Some(next)) => {
                            let open =
                                self.variables.contains(&one) || other.variables.contains(&next);
                            if one != next && !open {
                                return false;
                            }
                        }
                        _ => return false,
                    }
                }
            }
            _ => match (self.fits.get(at), other.fits.get(at)) {
                (Some(ours), Some(theirs)) => ours.1 == theirs.1,
                _ => false,
            },
        }
    }
}

/// A call with its file and what that one imports.
type Place<'a> = (u32, &'a Imports, &'a Ref);

/// How well an argument fits a parameter: the type itself, a wider number (the nearest first),
/// a type above it (the nearest first), its wrapper, or nothing that speaks against it.
const SAME: u8 = 41;
/// A type parameter of C# becomes the type itself; the same type without one comes first.
const GENERIC: u8 = 40;
const WIDER: u8 = 39;
const ABOVE: u8 = 20;
const WRAPPED: u8 = 5;
const POSSIBLE: u8 = 1;
/// The signature does not show the parameter: it neither wins nor loses.
const UNSEEN: u8 = 0;
/// More overloads than anyone writes by hand. Each call would be compared with all of them.
const MOST_OVERLOADS: usize = 256;

/// Types of .NET that hold a value and so are never `null`.
const STRUCTS: [&str; 24] = [
    "ArraySegment",
    "BigInteger",
    "CancellationToken",
    "Complex",
    "DateOnly",
    "DateTime",
    "DateTimeOffset",
    "Guid",
    "Half",
    "ImmutableArray",
    "Index",
    "IntPtr",
    "KeyValuePair",
    "Memory",
    "Range",
    "ReadOnlyMemory",
    "ReadOnlySpan",
    "Span",
    "TimeOnly",
    "TimeSpan",
    "UIntPtr",
    "ValueTask",
    "nint",
    "nuint",
];

/// Those of [`STRUCTS`] that are written in a format and compared with each other.
const DATES: [&str; 6] = [
    "DateOnly",
    "DateTime",
    "DateTimeOffset",
    "Guid",
    "TimeOnly",
    "TimeSpan",
];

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

/// All types above final classes of the platform. The type that the text states decides, so only a
/// complete list may exclude a parameter.
const INTERFACES: [(&str, &[&str]); 4] = [
    (
        "String",
        &[
            "CharSequence",
            "Comparable",
            "Serializable",
            "Constable",
            "ConstantDesc",
            "Object",
            "IEnumerable",
            "ICloneable",
            "IComparable",
            "IConvertible",
            "IEquatable",
            "IParsable",
            "ISpanParsable",
            "ReadOnlySpan",
            // Types of .NET that a string becomes without a cast.
            "PathString",
            "StringSegment",
            "StringValues",
            "XName",
            "XNamespace",
        ],
    ),
    // `typeof(Row)` in C#
    (
        "Type",
        &[
            "MemberInfo",
            "ICustomAttributeProvider",
            "IReflect",
            "Object",
        ],
    ),
    (
        "Class",
        &[
            "Type",
            "GenericDeclaration",
            "AnnotatedElement",
            "Serializable",
            "Constable",
            "TypeDescriptor",
            "OfField",
            "Object",
        ],
    ),
    (
        "StringBuilder",
        &[
            "CharSequence",
            "Appendable",
            "Comparable",
            "Serializable",
            "ISerializable",
            "Object",
        ],
    ),
];

const NUMBER: &[&str] = &[
    "Number",
    "Comparable",
    "Serializable",
    "Constable",
    "ConstantDesc",
    "Object",
];
const BOXED: &[&str] = &["Comparable", "Serializable", "Constable", "Object"];
const READER: &[&str] = &["Reader", "Readable", "Closeable", "AutoCloseable", "Object"];
const WRITER: &[&str] = &[
    "Writer",
    "Appendable",
    "Closeable",
    "Flushable",
    "AutoCloseable",
    "Object",
];

/// All types above some more types of Java. Other languages use the same names for their own.
const JAVA_TYPES: [(&str, &[&str]); 20] = [
    ("Byte", NUMBER),
    ("Short", NUMBER),
    ("Integer", NUMBER),
    ("Long", NUMBER),
    ("Float", NUMBER),
    ("Double", NUMBER),
    ("Boolean", BOXED),
    ("Character", BOXED),
    ("Closeable", &["AutoCloseable", "Object"]),
    ("AutoCloseable", &["Object"]),
    ("StringReader", READER),
    ("BufferedReader", READER),
    ("StringWriter", WRITER),
    ("PrintWriter", WRITER),
    ("BufferedWriter", WRITER),
    ("Collection", &["Iterable", "Object"]),
    (
        "List",
        &["Collection", "SequencedCollection", "Iterable", "Object"],
    ),
    ("Set", &["Collection", "Iterable", "Object"]),
    (
        "ArrayList",
        &[
            "List",
            "AbstractList",
            "AbstractCollection",
            "Collection",
            "SequencedCollection",
            "Iterable",
            "RandomAccess",
            "Cloneable",
            "Serializable",
            "Object",
        ],
    ),
    (
        "HashMap",
        &["Map", "AbstractMap", "Cloneable", "Serializable", "Object"],
    ),
];

const TEXT_WRITER: &[&str] = &[
    "TextWriter",
    "IAsyncDisposable",
    "IDisposable",
    "MarshalByRefObject",
    "Object",
];
const TEXT_READER: &[&str] = &["TextReader", "IDisposable", "MarshalByRefObject", "Object"];
const STREAM: &[&str] = &[
    "Stream",
    "IAsyncDisposable",
    "IDisposable",
    "MarshalByRefObject",
    "Object",
];

/// All types above some more types of C#.
const CSHARP_TYPES: [(&str, &[&str]); 8] = [
    ("StringWriter", TEXT_WRITER),
    ("StreamWriter", TEXT_WRITER),
    ("StringReader", TEXT_READER),
    ("StreamReader", TEXT_READER),
    ("MemoryStream", STREAM),
    ("FileStream", STREAM),
    (
        "List",
        &[
            "IList",
            "ICollection",
            "IEnumerable",
            "IReadOnlyList",
            "IReadOnlyCollection",
            "Object",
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
            "ISerializable",
            "IDeserializationCallback",
            "Object",
        ],
    ),
];

/// Types that every array of C# has or becomes without a cast.
const ARRAY: [&str; 8] = [
    "Array",
    "IList",
    "ICollection",
    "IEnumerable",
    "IReadOnlyList",
    "IReadOnlyCollection",
    "ReadOnlySpan",
    "Span",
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
        if targets.len() > MOST_OVERLOADS {
            return None;
        }
        let forms_text = forms;
        let (types, forms) = counted(forms);
        let forms: Vec<&str> = forms.split(',').filter(|form| !form.is_empty()).collect();
        let names: Vec<Option<&str>> = forms.iter().map(|form| named(form).0).collect();
        let arguments: Vec<Argument<'_>> = forms
            .iter()
            .map(|form| self.argument(file, imports, reference, named(form).1))
            .collect();
        let csharp = self.file_type(file) == Some(FileType::CSharp);
        let receiver_form = match (self.file_type(file), reference.qualifier.as_deref()) {
            (Some(FileType::Kotlin), Some(qualifier)) => kotlin_form(qualifier),
            (Some(FileType::CSharp), Some(qualifier)) => csharp_receiver(qualifier),
            _ => String::new(),
        };
        let receiver = self.argument(file, imports, reference, &receiver_form);
        let mut open: Vec<u32> = targets.iter().map(|&(symbol, _)| symbol).collect();
        // `Load<Row>()` means a method with one type parameter.
        let generic = |symbol: &u32| {
            let name = &self.symbols[*symbol as usize].name;
            csharp_variables(self.header(*symbol), name).len() == types
        };
        if types > 0 && open.iter().any(generic) {
            open.retain(generic);
        }
        // `Sink<TSink>(int limit)` needs the type in the call: no argument tells it.
        let told = |symbol: &u32| types > 0 || self.is_inferable(*symbol, &arguments, &names);
        if csharp && open.iter().any(told) {
            open.retain(told);
        }
        if csharp {
            // `void ILog.Write(string text)` is what runs for an `ILog`, and only for it.
            let parent = |symbol: u32| self.symbols[symbol as usize].parent;
            let through = open.iter().any(|&symbol| {
                let class = parent(symbol);
                class != NONE && self.symbols[class as usize].kind == SymKind::Iface
            });
            let stated =
                |symbol: u32| before_name(self.header(symbol), &reference.name).ends_with('.');
            let all = open.clone();
            open.retain(|&symbol| {
                stated(symbol) == through
                    || !all
                        .iter()
                        .any(|&other| parent(other) == parent(symbol) && stated(other) == through)
            });
            // `Run(() => 1)` is no `Run(Action done)`.
            for (at, argument) in arguments.iter().enumerate() {
                if !matches!(argument, Argument::Function(_)) || names[at].is_some() {
                    continue;
                }
                let Some(gives) = self.lambda_gives(file, reference.byte, at) else {
                    continue;
                };
                let fits = |symbol: &u32| {
                    let list = parameter_list(self.header(*symbol), &reference.name, false);
                    let list = list.unwrap_or_default();
                    let extension = list.first().is_some_and(|first| first.starts_with("this "))
                        && !self.names_class_of(reference, *symbol);
                    let taken = list.get(at + usize::from(extension));
                    let taken = taken.map_or("", |taken| written_type(taken, false));
                    match taken
                        .split('<')
                        .next()
                        .unwrap_or(taken)
                        .trim_end_matches('?')
                    {
                        "Action" => !gives,
                        "Func" | "Predicate" | "Expression" => gives,
                        _ => true,
                    }
                };
                if open.iter().any(fits) {
                    open.retain(fits);
                }
            }
            if types == 0 {
                self.retain_agreeing((file, imports, reference), &arguments, &names, &mut open);
            }
        }
        // `Read(text, out var row)` needs an `out` parameter there, and one needs the word.
        let handed = |symbol: &u32| self.hands_over(reference, *symbol, &forms, &names);
        if csharp && open.iter().any(handed) {
            open.retain(handed);
        }
        // An implementation that takes another number of arguments is none of this call.
        if open
            .iter()
            .any(|&symbol| self.takes(symbol, reference.arity))
        {
            open.retain(|&symbol| self.takes(symbol, reference.arity));
        }
        if open
            .iter()
            .any(|&symbol| self.accessible(file, reference, symbol))
        {
            open.retain(|&symbol| self.accessible(file, reference, symbol));
        }
        if arguments.is_empty() && receiver == Argument::Unknown && open.len() == targets.len() {
            return None;
        }
        let owner = |symbol: u32| {
            let class = self.symbols[symbol as usize].parent;
            // The parts of a `partial` class are one.
            let parts = self.dotnet_parts.get(&class);
            (
                parts.map_or(class, |parts| parts[0]),
                self.owner_name(symbol),
            )
        };
        let mut kept: Targets = Targets::new();
        // The overloads of a class whose methods take none of the arguments.
        let mut refused = Targets::new();
        // The one that runs unless an argument of unknown type is an `object`.
        let mut likely = false;
        let mut owners = 0;
        while let Some(&first) = open.first() {
            let (group, rest): (Vec<u32>, Vec<u32>) = open
                .iter()
                .partition(|&&symbol| owner(symbol) == owner(first));
            open = rest;
            owners += 1;
            let fitting: Vec<Taking<'_>> = group
                .iter()
                .filter(|&&symbol| self.takes(symbol, reference.arity))
                .filter(|&&symbol| {
                    let header = self.header(symbol);
                    let extended = if csharp {
                        csharp_extended(header, &reference.name)
                            .filter(|_| !self.names_class_of(reference, symbol))
                    } else {
                        let candidate = &self.symbols[symbol as usize];
                        (self.file_type(candidate.file) == Some(FileType::Kotlin))
                            .then(|| extended(&candidate.signature, &reference.name))
                            .flatten()
                    };
                    extended.is_none_or(|parameter| {
                        let variables = if csharp {
                            csharp_variables(header, &reference.name)
                        } else {
                            Vec::new()
                        };
                        self.passes(
                            file,
                            imports,
                            reference,
                            &receiver,
                            (parameter, ""),
                            symbol,
                            &variables,
                        )
                        .is_some()
                    })
                })
                .filter(|&&symbol| {
                    !csharp || types == 0 || self.takes_types((file, reference), forms_text, symbol)
                })
                .filter_map(|&symbol| {
                    let mut taking =
                        self.fit(file, imports, reference, &arguments, &names, symbol)?;
                    if csharp
                        && let Argument::Type(name, _) = receiver
                        && let Some(extended) =
                            csharp_extended(self.header(symbol), &reference.name)
                    {
                        let same = name == extended || taking.variables.contains(&extended);
                        taking.receiver = 1 + u8::from(same);
                    }
                    Some(taking)
                })
                .collect();
            // `[OverloadResolutionPriority(1)]`: only the highest ones take part.
            let priority = |taking: &Taking<'_>| {
                if csharp {
                    priority(&self.symbols[taking.symbol as usize].signature)
                } else {
                    0
                }
            };
            let highest = fitting.iter().map(priority).max().unwrap_or(0);
            let fitting: Vec<Taking<'_>> = fitting
                .into_iter()
                .filter(|taking| priority(taking) == highest)
                .collect();
            // Java chooses among the methods of the class and of all above it.
            let mut all: Vec<Taking<'_>> = Vec::new();
            let java = self.file_type(file) == Some(FileType::Java);
            if java && !fitting.is_empty() {
                let above = self.methods_above(first);
                let above = above.iter().copied();
                let above = above.filter(|&method| self.takes(method, reference.arity));
                all.extend(above.filter_map(|method| {
                    self.fit(file, imports, reference, &arguments, &names, method)
                }));
            }
            let candidates: Vec<&Taking<'_>> = fitting.iter().chain(&all).collect();
            let place = (file, imports, reference);
            let best = self
                .best(place, &arguments, &candidates, false)
                .or_else(|| {
                    let best = csharp
                        .then(|| self.best(place, &arguments, &candidates, true))
                        .flatten();
                    likely |= best.is_some();
                    best
                });
            // The method that an `override` replaces counts where its class declares it, beside the
            // other ones there.
            let best = best.map(|best| {
                let overrides = csharp
                    && before_name(self.header(best), &reference.name)
                        .split_whitespace()
                        .any(|word| word == "override");
                if !overrides {
                    return best;
                }
                let above = self.methods_above(first);
                let above: Vec<Taking<'_>> = above
                    .iter()
                    .filter(|&&method| self.takes(method, reference.arity))
                    .filter_map(|&method| {
                        self.fit(file, imports, reference, &arguments, &names, method)
                    })
                    .collect();
                let own = fitting.iter().filter(|taking| taking.symbol == best);
                let together: Vec<&Taking<'_>> = own.chain(&above).collect();
                self.best(place, &arguments, &together, false)
                    .unwrap_or(best)
            });
            match best {
                Some(best) => kept.push((best, confidence)),
                None if fitting.is_empty() => {
                    // `Visit(node)` beside `override Visit(Leaf leaf)` runs the method above.
                    let above = self.inherited_method(place, &arguments, (&names, types), first);
                    match above {
                        Some(above) if kept.iter().any(|&(symbol, _)| symbol == above) => {}
                        Some(above) => kept.push((above, confidence)),
                        None => {
                            refused
                                .extend(group.iter().map(|&symbol| (symbol, Confidence::Inferred)));
                        }
                    }
                }
                None => {
                    // An `internal` method of another project comes behind the open ones.
                    let inside = |symbol: u32| {
                        let target = self.symbols[symbol as usize].file;
                        let head = before_name(self.header(symbol), &reference.name);
                        head.split_whitespace().any(|word| word == "internal")
                            && !self.dotnet_projects.same(file, target)
                    };
                    let open = csharp && fitting.iter().any(|taking| !inside(taking.symbol));
                    let left = fitting
                        .iter()
                        .map(|taking| taking.symbol)
                        .filter(|&symbol| !open || !inside(symbol));
                    kept.extend(left.map(|symbol| (symbol, Confidence::Inferred)));
                    // An argument does not tell between the own method and one above it.
                    kept.extend(
                        all.iter()
                            .map(|taking| (taking.symbol, Confidence::Inferred)),
                    );
                }
            }
        }
        // C# asks for an extension only where no method of the type takes the arguments.
        let added = |target: &(u32, Confidence)| {
            self.symbols[target.0 as usize].signature.contains("(this ")
        };
        if kept.is_empty() {
            // `When("a", ..)` beside a method `When(Func<Row, bool>, ..)` of the class.
            if csharp
                && let Some(added) = self.extensions_beside(file, imports, reference, &refused)
            {
                let chosen = self
                    .matching_overloads(file, imports, reference, forms_text, &added, confidence);
                return Some(chosen.unwrap_or(Outcome::Targets(added, Confidence::Inferred)));
            }
            if csharp {
                // `context.Debug("a")` is no `Debug(this Sink sink, Level level)`; what the class
                // itself has is at best meant.
                return Some(if refused.iter().all(added) {
                    Outcome::Unresolved
                } else {
                    Outcome::Targets(refused, Confidence::Inferred)
                });
            }
            kept = refused;
        }
        let known = !arguments.contains(&Argument::Unknown);
        if csharp && known && reference.qualifier.is_some() && !kept.iter().all(added) {
            kept.retain(|target| !added(target));
        }
        let same = |&(symbol, _): &(u32, Confidence)| targets.iter().any(|it| it.0 == symbol);
        if kept.len() == targets.len() && kept.iter().all(same) {
            return None;
        }
        // Overloads of one class were inferred only because there were several. The arguments of an
        // extension of Kotlin say nothing about what it is called on.
        let certain = |symbol: u32| {
            let method = &self.symbols[symbol as usize];
            if self.file_type(method.file) == Some(FileType::Kotlin)
                && let Some(extended) = extended(&method.signature, &reference.name)
            {
                let is = |class: u32| *self.symbols[class as usize].name == *extended;
                return match &receiver {
                    Argument::Type(name, _) if *name == extended => true,
                    Argument::Type(_, class) if *class != NONE => {
                        self.declaring_types(*class).into_iter().any(is)
                    }
                    _ => reference.qualifier.is_none(),
                };
            }
            !self.symbols[symbol as usize].signature.contains("(this ")
                || reference.qualifier.is_none()
                || !self.instance_method_named(&reference.name)
        };
        let single = kept.len() == 1 && owners == 1 && !likely && certain(kept[0].0);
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

    /// The extension of Kotlin or C# that a call means where no method of the class takes that
    /// many arguments:
    /// `inspector.data(name, null)` beside a method `data` with three parameters.
    pub(super) fn extension_beside(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        targets: &Targets,
    ) -> Option<Outcome> {
        let method = |symbol: u32| {
            let symbol = &self.symbols[symbol as usize];
            symbol.parent != NONE
                && !symbol.signature.contains("(this ")
                && extended(&symbol.signature, &reference.name).is_none()
        };
        if reference.kind != facts::RefKind::Call
            || reference.arity == facts::NO_ARITY
            || targets
                .iter()
                .any(|&(symbol, _)| !method(symbol) || self.takes(symbol, reference.arity))
        {
            return None;
        }
        if self.file_type(file) == Some(FileType::CSharp) {
            let added = self.extensions_beside(file, imports, reference, targets)?;
            let taking = |&(symbol, _): &(u32, Confidence)| self.takes(symbol, reference.arity);
            let taking: Targets = added.into_iter().filter(taking).collect();
            return (!taking.is_empty()).then_some(Outcome::Targets(taking, Confidence::Inferred));
        }
        // The methods that implement the one of the class stand among the targets.
        let found = targets.iter().find_map(|&(symbol, _)| {
            let class = self.symbols[symbol as usize].parent;
            let class = self.symbols[class as usize].name.as_str();
            self.extension(file, imports, reference.scope, &reference.name, Some(class))
        })?;
        let Outcome::Targets(mut targets, confidence) = found else {
            return None;
        };
        targets.retain(|&mut (symbol, _)| self.takes(symbol, reference.arity));
        (!targets.is_empty()).then_some(Outcome::Targets(targets, confidence))
    }

    /// The extensions of the class of some methods of C# that take none of the arguments; nothing
    /// where they are extensions themselves.
    fn extensions_beside(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        refused: &Targets,
    ) -> Option<Targets> {
        let &(first, _) = refused.first()?;
        let method = &self.symbols[first as usize];
        reference.qualifier.as_ref()?;
        if method.parent == NONE || method.signature.contains("(this ") {
            return None;
        }
        // `log.With(level, "a")` of `With(this ILog log, Level level, ..)` for a class `Log : ILog`.
        self.declaring_types(method.parent)
            .into_iter()
            .find_map(|class| {
                let class = self.symbols[class as usize].name.as_str();
                let found = self.csharp_extension(file, imports, &reference.name, Some(class))?;
                let Outcome::Targets(mut targets, _) = found else {
                    return None;
                };
                targets.retain(|target| {
                    let signature = &self.symbols[target.0 as usize].signature;
                    super::dotnet::extended_type(signature) == Some(class)
                });
                (!targets.is_empty()).then_some(targets)
            })
    }

    /// Whether the arguments of a call tell every type parameter of a C# method. A lambda without
    /// written types tells its result alone.
    fn is_inferable(
        &self,
        method: u32,
        arguments: &[Argument<'_>],
        names: &[Option<&str>],
    ) -> bool {
        let header = self.header(method);
        let name = &self.symbols[method as usize].name;
        let variables = csharp_variables(header, name);
        let Some(list) = parameter_list(header, name, false).filter(|_| !variables.is_empty())
        else {
            return true;
        };
        let extension = list.first().is_some_and(|first| first.starts_with("this "));
        let shift = usize::from(extension && list.len() > arguments.len());
        variables.iter().all(|variable| {
            list.iter().enumerate().any(|(at, parameter)| {
                let written = written_type(parameter, false);
                let at = at.checked_sub(shift);
                let argument = at.and_then(|at| arguments.get(at));
                let positional = at.and_then(|at| names.get(at)).is_none_or(Option::is_none);
                let shown = match argument {
                    Some(Argument::Function(Some(_))) if positional => {
                        match written.split_once('<') {
                            Some(("Func", types)) => types.rsplit(',').next().unwrap_or(types),
                            Some(("Action" | "Predicate", _)) => "",
                            _ => written,
                        }
                    }
                    _ => written,
                };
                type_words(shown).any(|word| word == *variable)
            })
        })
    }

    /// Drops the methods whose type parameter stands for several arguments without a common type:
    /// `Same(1, "a")` is no `Same<T>(T a, T b)`. What is an `object` for all of them goes to the
    /// method that says so.
    fn retain_agreeing(
        &self,
        (file, imports, reference): Place<'_>,
        arguments: &[Argument<'_>],
        names: &[Option<&str>],
        open: &mut Vec<u32>,
    ) {
        if arguments.len() < 2 || open.len() < 2 || names.iter().any(Option::is_some) {
            return;
        }
        let plain = |method: u32| {
            csharp_variables(self.header(method), &self.symbols[method as usize].name).is_empty()
        };
        let stated = open.iter().any(|&method| plain(method));
        let agrees = |&method: &u32| {
            let header = self.header(method);
            let name = &self.symbols[method as usize].name;
            let variables = csharp_variables(header, name);
            let Some(mut list) = parameter_list(header, name, false) else {
                return true;
            };
            if list.first().is_some_and(|first| first.starts_with("this "))
                && !self.names_class_of(reference, method)
            {
                list.remove(0);
            }
            variables.iter().all(|variable| {
                let given: Vec<&Argument<'_>> = list
                    .iter()
                    .zip(arguments)
                    .filter(|(parameter, _)| written_type(parameter, false) == *variable)
                    .map(|(_, argument)| argument)
                    .collect();
                let mut types: Vec<&str> = Vec::new();
                for argument in &given {
                    match argument {
                        Argument::Type(name, _) => {
                            let number = name.strip_prefix('#').and_then(|it| it.parse().ok());
                            let name = number.map_or(*name, |value| number_type(value, true));
                            if !types.contains(&name) {
                                types.push(name);
                            }
                        }
                        Argument::Null => {}
                        _ => return true,
                    }
                }
                if types.len() < 2 {
                    return true;
                }
                let takes = |wanted: &&str| {
                    given.iter().all(|argument| {
                        let to = (*wanted, *wanted);
                        self.passes(file, imports, reference, argument, to, method, &[])
                            .is_some()
                    })
                };
                match types.iter().find(|wanted| takes(wanted)) {
                    Some(&"Object") => !stated,
                    Some(_) => true,
                    None => false,
                }
            })
        };
        if open.iter().any(agrees) {
            open.retain(agrees);
        }
    }

    /// Whether `out` and `ref` stand at the same arguments of a C# call as at the parameters.
    fn hands_over(
        &self,
        reference: &Ref,
        method: u32,
        forms: &[&str],
        names: &[Option<&str>],
    ) -> bool {
        let candidate = &self.symbols[method as usize];
        let Some(list) = parameter_list(self.header(method), &candidate.name, false) else {
            return true;
        };
        let extension = candidate.signature.contains("(this ");
        let shift = usize::from(extension && !self.names_class_of(reference, method));
        forms.iter().enumerate().all(|(at, form)| {
            let Some(parameter) = list.get(at + shift) else {
                return true;
            };
            let states = |word: &str| {
                let declared = parameter.split('=').next().unwrap_or(parameter);
                declared.split_whitespace().any(|stated| stated == word)
            };
            names.get(at).copied().flatten().is_some()
                || ["out", "ref"]
                    .iter()
                    .all(|word| (form.strip_prefix('?') == Some(word)) == states(word))
        })
    }

    /// Whether the receiver of a call is the class of the method: `Rows.Load(store, 1)` passes
    /// `this Store store` as an argument.
    pub(super) fn names_class_of(&self, reference: &Ref, method: u32) -> bool {
        let class = self.symbols[method as usize].parent;
        reference.qualifier.as_deref().is_none_or(|qualifier| {
            class != NONE && simple(qualifier) == self.symbols[class as usize].name.as_str()
        })
    }

    /// The overload that comes before all others; with `likely` an argument of unknown type is no
    /// `object`.
    fn best(
        &self,
        place: Place<'_>,
        arguments: &[Argument<'_>],
        candidates: &[&Taking<'_>],
        likely: bool,
    ) -> Option<u32> {
        let best = candidates.iter().find(|ours| {
            candidates.iter().all(|theirs| {
                ours.symbol == theirs.symbol || self.beats(place, arguments, ours, theirs, likely)
            })
        });
        best.map(|best| best.symbol)
    }

    /// The methods of the name of one in the classes above its own, without those that a method
    /// below overrides.
    fn methods_above(&self, method: u32) -> std::rc::Rc<[u32]> {
        if let Some(known) = super::METHODS_ABOVE.with_borrow(|known| known.get(&method).cloned()) {
            return known;
        }
        let found: std::rc::Rc<[u32]> = self.find_methods_above(method).into();
        super::METHODS_ABOVE.with_borrow_mut(|known| {
            known.insert(method, std::rc::Rc::clone(&found));
        });
        found
    }

    fn find_methods_above(&self, method: u32) -> Vec<u32> {
        let name = self.symbols[method as usize].name;
        let shape = |method: u32| {
            let list = parameters(self.header(method), &name)?;
            Some(list.into_iter().map(simple).collect::<Vec<_>>())
        };
        let class = self.symbols[method as usize].parent;
        let own = self.members_direct(class, name.as_str());
        let mut shapes: super::HashSet<_> = own.iter().map(|&method| shape(method)).collect();
        let mut found = Vec::new();
        let mut classes: Vec<u32> = self
            .supertypes
            .get(&class)
            .map_or_else(Vec::new, |ids| ids.to_vec());
        let mut at = 0;
        while at < classes.len() {
            let class = classes[at];
            at += 1;
            for method in self.members_direct(class, name.as_str()) {
                let own = shape(method);
                let hidden = before_name(&self.symbols[method as usize].signature, &name)
                    .split_whitespace()
                    .any(|word| word == "private");
                if own.is_some() && !hidden && shapes.insert(own) {
                    found.push(method);
                }
            }
            for &parent in self.supertypes.get(&class).into_iter().flatten() {
                if !classes.contains(&parent) {
                    classes.push(parent);
                }
            }
        }
        found
    }

    /// Whether a call can name a method: a private one belongs to its class, in Java to its file.
    fn accessible(&self, file: u32, reference: &Ref, method: u32) -> bool {
        let symbol = &self.symbols[method as usize];
        let head = before_name(&symbol.signature, &symbol.name);
        let states = |word: &str| head.split_whitespace().any(|stated| stated == word);
        if self.file_type(symbol.file) == Some(FileType::Java) {
            return symbol.file == file || !states("private");
        }
        // `void IStore.Load()` belongs to the interface.
        if self.file_type(symbol.file) != Some(FileType::CSharp)
            || symbol.parent == NONE
            || head.is_empty()
            || head.ends_with('.')
            || ["public", "internal"].into_iter().any(states)
            || self.symbols[symbol.parent as usize].kind == SymKind::Iface
        {
            return true;
        }
        // Parts of one class stand in several files.
        let class = &self.symbols[symbol.parent as usize].name;
        let around = |&class: &u32| self.type_around(self.symbols[class as usize].parent);
        if states("protected") {
            return std::iter::successors(self.enclosing_type(file, reference.scope), around).any(
                |own| {
                    let above = self.declaring_types(own);
                    above
                        .iter()
                        .any(|&above| self.symbols[above as usize].name == *class)
                },
            );
        }
        std::iter::successors(self.enclosing_type(file, reference.scope), around)
            .any(|own| self.symbols[own as usize].name == *class)
    }

    /// Whether one overload comes before another: it fits every argument at least as well and one
    /// better, or takes the same types and has no type parameters or leaves no parameter without an
    /// argument.
    fn beats(
        &self,
        (file, imports, reference): Place<'_>,
        arguments: &[Argument<'_>],
        ours: &Taking<'_>,
        theirs: &Taking<'_>,
        likely: bool,
    ) -> bool {
        let differs =
            |at: usize| !ours.same_type(theirs, at) || ours.is_open(at) != theirs.is_open(at);
        let unseen = |(at, fit): (usize, &Fit<'_>)| fit.0 == UNSEEN && differs(at);
        if theirs.fits.iter().enumerate().any(unseen) {
            return false;
        }
        if ours.receiver < theirs.receiver {
            return false;
        }
        let own = self.symbols[ours.symbol as usize].file;
        let csharp = self.file_type(own) == Some(FileType::CSharp);
        let java = self.file_type(own) == Some(FileType::Java);
        let (mut better, mut same) = (ours.receiver > theirs.receiver, true);
        let fits = arguments.iter().zip(ours.fits.iter().zip(&theirs.fits));
        for (at, (argument, (left, right))) in fits.enumerate() {
            let equal = ours.same_type(theirs, at);
            same &= equal;
            let single = left.0 != UNSEEN && right.1.ends_with("...") && !left.1.ends_with("...");
            let array = matches!(argument, Argument::Type(name, _) if name.ends_with("[]"));
            let last = java && left.1.ends_with("...") && !right.1.ends_with("...");
            if last && !array && right.0 != UNSEEN {
                // Java looks for a method of variable arity only where no other takes the arguments.
                return false;
            }
            let ahead = match argument {
                // `log(String, T)` comes before `log(String, Object...)` for all but an array; in C#
                // the list only loses where its element fits no better.
                Argument::Type(..) | Argument::Nullable(..) if csharp => {
                    left.0 > right.0 || single && left.0 == right.0
                }
                Argument::Type(name, _) => {
                    left.0 > right.0 || single && !array && (java || *name != "Object")
                }
                Argument::Function(_) | Argument::Items if csharp => left.0 > right.0,
                // `Source` and `lib.Source` have one short name.
                Argument::Function(_) | Argument::Null => {
                    !equal
                        && left.0 != UNSEEN
                        && self.narrower(
                            file,
                            imports,
                            reference,
                            (ours.symbol, left.1),
                            (theirs.symbol, right.1),
                        )
                }
                Argument::Unknown if likely => {
                    let alone = |taking: &Taking<'_>| {
                        let written = taking.types.get(at).copied().unwrap_or_default();
                        taking.variables.contains(&written.trim_end_matches('?'))
                    };
                    // `where T : struct` is not known to hold.
                    left.0 != UNSEEN
                        && alone(ours)
                        && right.1.trim_end_matches("...").trim_end_matches('?') == "Object"
                }
                Argument::Unknown | Argument::Items | Argument::Nullable(..) => false,
            };
            // Of an unknown argument nothing is learned unless both take the same type, nor of a
            // known one where only the type arguments differ.
            let level = match argument {
                Argument::Type(..) | Argument::Nullable(..) => {
                    left.0 == right.0 && (equal || left.1 != right.1)
                }
                // `T` becomes the type of the argument, `object` only takes it.
                Argument::Unknown if ours.is_open(at) != theirs.is_open(at) => false,
                _ => equal && left.1.ends_with("...") == right.1.ends_with("..."),
            };
            if !ahead && !level {
                return false;
            }
            better |= ahead;
        }
        // C# takes the method without type parameters first.
        let plain = csharp && ours.variables.is_empty() && !theirs.variables.is_empty();
        let generic = csharp && !ours.variables.is_empty() && theirs.variables.is_empty();
        better || same && !generic && (plain || !ours.spare && theirs.spare)
    }

    /// Whether a parameter takes only values that another takes too: `null` and a lambda go to the
    /// narrower.
    fn narrower(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        ours: (u32, &str),
        theirs: (u32, &str),
    ) -> bool {
        let shown = |name: &str| name != "?" && !name.ends_with("...");
        if !shown(ours.1) || !shown(theirs.1) {
            return false;
        }
        let fit = |from: (u32, &str), to: (u32, &str)| {
            let own = self.symbols[from.0 as usize].file;
            let scope = Some(from.0 - self.base[own as usize]);
            let name = from.1.trim_end_matches('?');
            let class = self.held_class(own, None, scope, name);
            let given = if name == from.1 {
                Argument::Type(name, class)
            } else {
                self.nullable(csharp_type(name), class)
            };
            self.passes(file, imports, reference, &given, (to.1, ""), to.0, &[])
        };
        match (fit(ours, theirs), fit(theirs, ours)) {
            (Some(_), None) => true,
            // What the project states to stand below cannot stand above as well.
            (Some(up), Some(down)) => up > POSSIBLE && down == POSSIBLE,
            _ => false,
        }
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
            // The receiver tells what `Self` of Swift is.
            if result == "Self" && self.file_type(method.file) == Some(FileType::Swift) {
                return None;
            }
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
            let signature = &self.symbols[symbol as usize].signature;
            // `store.Save(1)` of `Save(this Store store, int id)`
            let extension = signature.contains("(this ");
            let arity = usize::from(arity);
            return self
                .parameters_of(symbol)
                .is_none_or(|(required, total, open)| {
                    arity == usize::from(facts::NO_ARITY)
                        || (required..=total).contains(&arity)
                        || extension && (required..=total).contains(&(arity + 1))
                        || open && arity + 1 >= required
                });
        }
        let count = super::known::declared(&LISTS, self.generation, symbol, || {
            let name = &self.symbols[symbol as usize].name;
            parameters(self.header(symbol), name).map(|list| {
                let open = list.last().is_some_and(|last| last.ends_with("..."));
                (list.len(), open)
            })
        });
        count.is_none_or(|(count, open)| {
            arity == facts::NO_ARITY
                || count == usize::from(arity)
                || open && usize::from(arity) + 1 >= count
        })
    }

    /// Puts the inherited method in the place of one that does not take the arguments and drops what
    /// takes another number of them: `rows.add(1)` is no `add(int, int)`, but the method of a library.
    pub(super) fn retain_callable(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        forms: Option<&str>,
        targets: &mut Targets,
    ) {
        let parent = |symbol: u32| self.symbols[symbol as usize].parent;
        let taking: Vec<u32> = targets
            .iter()
            .filter(|(symbol, _)| self.takes(*symbol, reference.arity))
            .map(|&(symbol, _)| parent(symbol))
            .collect();
        let several = targets.len() > 1;
        let mut changed = false;
        for (symbol, _) in targets.iter_mut() {
            // Another overload of the class takes them.
            if several && taking.contains(&parent(*symbol)) {
                continue;
            }
            let inherited = self.inherited_overload(file, imports, reference, forms, *symbol);
            if let Some(inherited) = inherited {
                *symbol = inherited;
                changed = true;
            }
        }
        if changed && several {
            targets.sort_unstable();
            targets.dedup_by_key(|(symbol, _)| *symbol);
        }
        targets.retain(|(symbol, _)| {
            let target = &self.symbols[*symbol as usize];
            // Kotlin and Groovy have parameters that Java does not see as such.
            !target.kind.is_callable()
                || self.file_type(target.file) != self.file_type(file)
                || self.takes(*symbol, reference.arity)
        });
    }

    /// The inherited method that takes the arguments where the method of that name in the class
    /// itself does not: `json.getAsObject()` beside `getAsObject(String)`.
    fn inherited_overload(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        forms: Option<&str>,
        symbol: u32,
    ) -> Option<u32> {
        let (types, forms) = counted(forms.unwrap_or_default());
        let forms = forms.split(',').filter(|form| !form.is_empty()).map(named);
        let (names, arguments): (Vec<Option<&str>>, Vec<Argument<'_>>) = forms
            .map(|(name, form)| (name, self.argument(file, imports, reference, form)))
            .unzip();
        self.inherited_method(
            (file, imports, reference),
            &arguments,
            (&names, types),
            symbol,
        )
    }

    fn inherited_method(
        &self,
        (file, imports, reference): Place<'_>,
        arguments: &[Argument<'_>],
        (names, types): (&[Option<&str>], usize),
        symbol: u32,
    ) -> Option<u32> {
        // `Load<Row>()` means a method with one type parameter.
        let generic = |symbol: u32| {
            let name = &self.symbols[symbol as usize].name;
            types == 0 || csharp_variables(self.header(symbol), name).len() == types
        };
        let fit = |symbol: u32| {
            (self.takes(symbol, reference.arity) && generic(symbol))
                .then(|| self.fit(file, imports, reference, arguments, names, symbol))
                .flatten()
        };
        let class = self.symbols[symbol as usize].parent;
        if class == NONE || !self.symbols[symbol as usize].kind.is_callable() {
            return None;
        }
        if let Some(own) = fit(symbol) {
            // `visit(Object)` of the class comes behind `visit(Node)` of one above in Java.
            if self.file_type(file) != Some(FileType::Java) || arguments.is_empty() {
                return None;
            }
            let above: Vec<Taking<'_>> = self
                .methods_above(symbol)
                .iter()
                .copied()
                .filter_map(fit)
                .collect();
            let candidates: Vec<&Taking<'_>> = above.iter().chain([&own]).collect();
            return self
                .best((file, imports, reference), arguments, &candidates, false)
                .filter(|best| *best != symbol);
        }
        let name = self.symbols[symbol as usize].name;
        let mut classes: Vec<u32> = self.supertypes.get(&class)?.to_vec();
        let mut at = 0;
        while at < classes.len() {
            let class = classes[at];
            at += 1;
            let members = self.members_direct(class, name.as_str());
            let fitting: Vec<Taking<'_>> = members.into_iter().filter_map(fit).collect();
            let candidates: Vec<&Taking<'_>> = fitting.iter().collect();
            if let Some(first) = fitting.first() {
                let place = (file, imports, reference);
                let best = self.best(place, arguments, &candidates, false);
                // Of several that fit alike none is certain.
                return best.or_else(|| (fitting.len() == 1).then_some(first.symbol));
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
        if form.contains('|') {
            let sides = form.split('|').map(|side| match side.strip_suffix("??") {
                // `count ?? 1` is a number whatever `count` is.
                Some(left) => match self.argument(file, imports, reference, left) {
                    Argument::Nullable(name, class) => Argument::Type(name, class),
                    left => left,
                },
                None => self.argument(file, imports, reference, side),
            });
            let sides: smallvec::SmallVec<[Argument<'_>; 4]> = sides.collect();
            let value = sides.iter().copied().reduce(either);
            // `format ?? Rows.Format` of C# has the type of `format`, whatever the other side is.
            if form.contains("??|")
                && value == Some(Argument::Unknown)
                && self.file_type(file) == Some(FileType::CSharp)
                && let Some(left @ Argument::Type(..)) = sides.first()
            {
                return *left;
            }
            return match value.unwrap_or(Argument::Unknown) {
                Argument::Type(name, class) if sides.contains(&Argument::Null) => {
                    if self.file_type(file) == Some(FileType::CSharp) {
                        self.nullable(name, class)
                    } else {
                        // `c ? 1 : null` is an `Integer`.
                        let boxed = PRIMITIVES.iter().find(|(plain, _)| *plain == name);
                        Argument::Type(boxed.map_or(name, |(_, boxed)| *boxed), class)
                    }
                }
                value => value,
            };
        }
        if let Some(parts) = form.strip_prefix('+') {
            let parts = parts.split('+');
            let mut parts = parts.map(|part| self.argument(file, imports, reference, part));
            let first = parts.next();
            // `Level.Low + 1` is a level.
            if let Some(Argument::Type(_, class)) = first
                && class != NONE
                && self.symbols[class as usize].kind == SymKind::Enum
                && self.file_type(file) == Some(FileType::CSharp)
            {
                return first.unwrap_or(Argument::Unknown);
            }
            let is_enum =
                |class: u32| class != NONE && self.symbols[class as usize].kind == SymKind::Enum;
            let parts = first.into_iter().chain(parts);
            return arithmetic(self.file_type(file), is_enum, parts);
        }
        if let Some(name) = form.strip_prefix('=').and_then(|it| it.strip_suffix('?')) {
            let name = name.split('<').next().unwrap_or(name);
            let class = self.held_class(file, Some(imports), reference.scope, name);
            return self.nullable(name, class);
        }
        if let Some(name) = form.strip_prefix('=').filter(|it| is_delegate(it)) {
            let name = crate::domain::name::Name::new(&name.replace('&', ","));
            return Argument::Type(name.as_str(), NONE);
        }
        if let Some(name) = form.strip_prefix('=') {
            // `=Class<Row>`
            return Argument::Type(name.split('<').next().unwrap_or(name), NONE);
        }
        if let Some(parameters) = form.strip_prefix("->") {
            return Argument::Function(parameters.parse().ok());
        }
        let (form, marked) = match form.strip_suffix('?') {
            Some(form) if form.starts_with('@') => (form, true),
            _ => (form, false),
        };
        let csharp = self.file_type(file) == Some(FileType::CSharp);
        let Some(path) = form.strip_prefix('@') else {
            return match form {
                "null" => Argument::Null,
                "[]" => Argument::Items,
                _ => Argument::Unknown,
            };
        };
        if csharp && let Some(function) = self.named_method(file, reference, path) {
            return function;
        }
        // `Action<Row> done` is no `Action`.
        if csharp
            && let Some(binding) =
                self.binding(file, reference.scope, path, reference.line, reference.byte)
            && binding.declared
            && is_delegate(&binding.type_name)
        {
            let written = self.written_local(file, binding);
            let written = written.as_deref().unwrap_or(&binding.type_name);
            let written = crate::domain::name::Name::new(written.trim_end_matches('?'));
            return Argument::Type(written.as_str(), NONE);
        }
        let value = self.path_value(file, imports, reference, path, marked);
        #[cfg(any(
            feature = "lang-java",
            feature = "lang-csharp",
            feature = "lang-dart",
            feature = "lang-kotlin",
            feature = "lang-swift"
        ))]
        // `T` of `Result<char>.Value` says nothing, the receiver does; the value of `var next` is
        // followed with its type arguments.
        let followed = || {
            let binding = self.binding(file, reference.scope, path, reference.line, reference.byte);
            binding.is_some_and(|binding| !binding.declared)
        };
        if (value == Argument::Unknown
            || matches!(value, Argument::Type(name, NONE) if is_variable(name))
            || followed())
            && self.has_flow(file)
            && let Some((name, class)) = self.flow_argument(file, imports, reference, path)
        {
            return Argument::Type(shared_name(csharp, name), class);
        }
        #[cfg(any(
            feature = "lang-java",
            feature = "lang-csharp",
            feature = "lang-dart",
            feature = "lang-kotlin",
            feature = "lang-swift"
        ))]
        if value == Argument::Unknown
            && csharp
            && self.flow_names_method(file, imports, reference, path)
        {
            return Argument::Function(None);
        }
        value
    }

    /// A method of the class around a call of C# that is handed on by its name, with the number of
    /// its parameters where all of the name have as many.
    fn named_method(&self, file: u32, reference: &Ref, name: &str) -> Option<Argument<'static>> {
        let plain = name.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
        if !plain
            || self
                .binding(file, reference.scope, name, reference.line, reference.byte)
                .is_some()
        {
            return None;
        }
        let methods = self.enclosing_members(file, reference.scope, name);
        let mut counts = methods.iter().map(|&method| {
            let symbol = &self.symbols[method as usize];
            let callable = symbol.kind == SymKind::Method;
            callable.then(|| csharp_parameters(self.header(method), name).map(|list| list.len()))
        });
        let first = counts.next()??;
        let same = counts.all(|count| count == Some(first));
        Some(Argument::Function(first.filter(|_| same)))
    }

    /// The value of `store.rows()[0].name`; a `marked` one can be nothing.
    fn path_value<'t>(
        &'t self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &'t str,
        marked: bool,
    ) -> Argument<'t> {
        let own = self.enclosing_type(file, reference.scope);
        let csharp = self.file_type(file) == Some(FileType::CSharp);
        let kotlin = matches!(
            self.file_type(file),
            Some(FileType::Kotlin | FileType::Scala | FileType::Groovy)
        );
        // The keywords of the languages in the words that they share here.
        let shared = |name: &'t str| {
            if csharp {
                csharp_type(simple(name))
            } else if name.ends_with("[]") {
                name
            } else if kotlin {
                jvm_type(simple(name))
            } else {
                simple(name)
            }
        };
        let held = |name: &'t str| {
            let class = self.held_class(file, Some(imports), reference.scope, name);
            (name, class)
        };
        // `rows[0]`, `this._rows[0]` of a list or dictionary
        if csharp && let Some(list) = path.strip_suffix("[]") {
            let list = list.strip_prefix("this.").unwrap_or(list);
            let bound = self.binding(file, reference.scope, list, reference.line, reference.byte);
            let written = match bound {
                Some(binding) => Some(binding.type_name.as_str()),
                None => own.and_then(|own| self.field_types.get(&(own, list)).copied()),
            };
            return written
                .and_then(list_item)
                .map_or(Argument::Unknown, |item| {
                    let (name, class) = held(item);
                    Argument::Type(shared(name), class)
                });
        }
        let mut parts = path.split('.');
        let first = parts.next().unwrap_or_default();
        let mut found: Option<Held<'t>> = if first == "this" {
            own.map(|class| (self.symbols[class as usize].name.as_str(), class))
        } else if let Some(called) = first.strip_suffix("()") {
            own.and_then(|class| self.part_type(class, first))
                .or_else(|| {
                    // `named("x")` of a class around this one or of a static import
                    let mut methods = self.enclosing_members(file, reference.scope, called);
                    if let Some(Target::Symbols(imported)) = imports.names.get(called)
                        && methods.is_empty()
                    {
                        methods = imported.clone();
                    }
                    self.shared_result(&methods, called)
                })
                // `Row(1)`
                .or_else(|| {
                    let class = kotlin && called.starts_with(char::is_uppercase);
                    (class && self.types_by_name.contains_key(called)).then(|| held(called))
                })
                .or_else(|| {
                    kotlin
                        .then(|| self.function_result("", called))
                        .flatten()
                        .map(held)
                })
        } else if kotlin && matches!(first, "KClass" | "Class") {
            Some((first, NONE))
        } else if let Some(binding) =
            self.binding(file, reference.scope, first, reference.line, reference.byte)
        {
            let name = binding.type_name.as_str();
            let kept = name.strip_prefix(facts::FULL_TYPE_PREFIX);
            let name = kept.map_or(name, |kept| kept.split('<').next().unwrap_or(kept));
            // `Box<Row> box` of C# is no `Row`.
            let written = (csharp && binding.declared)
                .then(|| self.written_local(file, binding))
                .flatten()
                .and_then(|written| written.split_once('<').map(|(head, _)| head.to_owned()))
                .map(|head| crate::domain::name::Name::new(simple(&head)).as_str());
            let name = written.unwrap_or(name);
            if binding.declared && !name.contains(':') {
                Some(held(name))
            } else {
                // `var row = Row(1)`, `var row = store.open()`
                self.binding_type(file, imports, reference.scope, binding)
                    .and_then(|(types, _)| self.one_name(&types))
                    .or_else(|| self.value_name(file, imports, reference, binding))
            }
        } else {
            let around = |&class: &u32| self.type_around(self.symbols[class as usize].parent);
            std::iter::successors(own, around)
                .find_map(|class| self.held_field(class, first))
                // `Color.RED`, `Rows.of(1)`
                .or_else(|| {
                    let class = self.types_by_name.contains_key(first);
                    class.then(|| held(first))
                })
                // `Token.Same(1)` beside `Token<T>`
                .map(|(name, class)| {
                    let plain = csharp.then(|| self.plain_class(file, imports, class, name));
                    (name, plain.flatten().unwrap_or(class))
                })
                .or_else(|| {
                    let class = self.constant_class(file, imports, reference, first)?;
                    Some((self.symbols[class as usize].name.as_str(), class))
                })
                // `Error` behind `using static Shop.Level;`
                .or_else(|| {
                    let classes = if csharp {
                        self.static_usings(file)
                    } else {
                        Vec::new()
                    };
                    classes
                        .into_iter()
                        .find_map(|class| self.part_type(class, first))
                })
                // `int.Parse(text)`
                .or_else(|| {
                    let plain = csharp && is_primitive(csharp_type(first)) || first == "string";
                    (plain && path.contains('.')).then(|| (csharp_type(first), NONE))
                })
                // `Integer.valueOf(1)`
                .or_else(|| {
                    let class = path.contains('.') && first.starts_with(char::is_uppercase);
                    class.then_some((first, NONE))
                })
        };
        for part in parts {
            // `table.rows[0]` is an element where the class says that `rows` is an array.
            let read = part;
            let part = part.trim_end_matches("[]");
            found = found.and_then(|(name, class)| {
                if name.ends_with("[]") {
                    return matches!(part, "length" | "Length").then_some(("int", NONE));
                }
                // `count.Value` of `int? count`
                let plain = name.trim_end_matches('?');
                if csharp && part == "Value" && is_primitive(csharp_type(plain)) {
                    return Some((plain, NONE));
                }
                let stated = (class != NONE)
                    .then(|| self.part_type(class, part))
                    .flatten()
                    .or_else(|| {
                        let called = part.strip_suffix("()").filter(|_| csharp)?;
                        self.extension_result(shared(name), called)
                    });
                stated
                    .or_else(|| {
                        let called = part.strip_suffix("()").filter(|_| kotlin)?;
                        self.function_result(simple(name), called).map(held)
                    })
                    .or_else(|| {
                        let given = self.platform_gives(file, class, name, part);
                        let given = given.or_else(|| platform_result(shared(name), part));
                        given.map(|name| (name, NONE))
                    })
                    .or_else(|| {
                        // `Calendar.getInstance()` makes one, `Thread.State.NEW` is one of the
                        // platform too.
                        let constant = self.file_type(file) == Some(FileType::Java)
                            && part.starts_with(char::is_uppercase)
                            && !part.ends_with(')')
                            && !PRIMITIVES.iter().any(|(_, boxed)| *boxed == name)
                            && self.platform_types(file, name).is_none();
                        let makes = name == first && is_factory(part) || constant;
                        (class == NONE && name.starts_with(char::is_uppercase) && makes)
                            .then_some((name, NONE))
                    })
            });
            let pairs = (read.len() - part.len()) / 2;
            for _ in 0..pairs {
                found = found.and_then(|(name, _)| Some(held(name.strip_suffix("[]")?)));
            }
        }
        match found {
            Some((name, class)) if csharp && (marked || name.ends_with('?')) => {
                self.nullable(shared(name.trim_end_matches('?')), class)
            }
            Some((name, class)) if !name.is_empty() => Argument::Type(shared(name), class),
            _ => Argument::Unknown,
        }
    }

    /// The type of a library that the value of a name has: `Span` of `var part = rows.AsSpan(1)`.
    fn value_name<'t>(
        &'t self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        binding: &'t facts::Binding,
    ) -> Option<Held<'t>> {
        let written = binding.type_name.as_str();
        let path = written
            .strip_prefix(facts::TYPEOF_PREFIX)
            .unwrap_or(written);
        // `level + 1` is a level again, other sums stay unknown.
        let shifted = path
            .strip_suffix(facts::STEP_SHIFT)
            .and_then(|path| path.strip_suffix('.'));
        let path = shifted.unwrap_or(path);
        let is_enum =
            |class: u32| class != NONE && self.symbols[class as usize].kind == SymKind::Enum;
        let read = path
            .chars()
            .all(|ch| ch.is_alphanumeric() || "_.()".contains(ch));
        let _guard = super::DepthGuard::enter().filter(|_| read && !path.is_empty())?;
        // The value stands in front of the name.
        let before = Ref {
            line: binding.line,
            byte: binding.value_byte,
            ..reference.clone()
        };
        match self.path_value(file, imports, &before, path, false) {
            Argument::Type(name, class) if shifted.is_none() || is_enum(class) => {
                Some((name, class))
            }
            _ => None,
        }
    }

    /// The class of the project that a type name means in a file; `NONE` for no or several ones and
    /// for a type of a library that has the name of one.
    fn held_class(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        name: &str,
    ) -> u32 {
        let Some((mut types, _)) = self.resolve_type(file, imports, scope, name) else {
            return NONE;
        };
        self.join_parts(&mut types);
        if types.len() == 1 { types[0] } else { NONE }
    }

    /// Whether a receiver without a name can be nothing: `(int?)null`.
    #[cfg(feature = "lang-csharp")]
    pub(super) fn receiver_is_optional(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> bool {
        let form = csharp_receiver(qualifier);
        form.ends_with('?')
            && matches!(
                self.argument(file, imports, reference, &form),
                Argument::Nullable(..)
            )
    }

    /// The type of a receiver without steps: `int` of `3`.
    #[cfg(feature = "lang-csharp")]
    pub(super) fn receiver_name(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> Option<&'static str> {
        let form = csharp_receiver(qualifier);
        match self.argument(file, imports, reference, &form) {
            Argument::Type(name, NONE) | Argument::Nullable(name, NONE) => {
                let number = name.strip_prefix('#').and_then(|it| it.parse().ok());
                let name = number.map_or(name, |value| number_type(value, true));
                Some(crate::domain::name::Name::new(name).as_str())
            }
            _ => None,
        }
    }

    /// The result that all C# methods `name` share which extend the type `receiver`.
    fn extension_result(&self, receiver: &str, name: &str) -> Option<Held<'_>> {
        let methods: Vec<u32> = self
            .by_name
            .get(name)?
            .iter()
            .copied()
            .filter(|&method| {
                self.file_type(self.symbols[method as usize].file) == Some(FileType::CSharp)
                    && csharp_extended(self.header(method), name) == Some(receiver)
            })
            .collect();
        self.shared_result(&methods, name)
    }

    /// The name that all of some classes have, with the class if it is one.
    fn one_name(&self, classes: &[u32]) -> Option<Held<'_>> {
        let &first = classes.first()?;
        let name = |class: u32| self.symbols[class as usize].name.as_str();
        let same = classes.iter().all(|&class| name(class) == name(first));
        same.then(|| (name(first), if classes.len() == 1 { first } else { NONE }))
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
    fn part_type(&self, class: u32, part: &str) -> Option<Held<'_>> {
        let symbol = &self.symbols[class as usize];
        let Some(method) = part.strip_suffix("()") else {
            let constant = symbol.kind == SymKind::Enum
                && self
                    .members(class, part)
                    .iter()
                    .any(|&member| self.symbols[member as usize].kind == SymKind::Const);
            return if constant {
                Some((symbol.name.as_str(), class))
            } else {
                self.held_field(class, part)
            };
        };
        let methods = self.members(class, method);
        match method {
            "name" if methods.is_empty() && symbol.kind == SymKind::Enum => Some(("String", NONE)),
            "ordinal" if methods.is_empty() && symbol.kind == SymKind::Enum => Some(("int", NONE)),
            _ => self.shared_result(&methods, method),
        }
    }

    /// The result that all methods of a name share. An argument is no call of one without a result.
    fn shared_result(&self, methods: &[u32], name: &str) -> Option<Held<'_>> {
        let mut results = methods.iter().filter_map(|&method| {
            let symbol = &self.symbols[method as usize];
            let signature = symbol.signature.as_str();
            let head = before_name(signature, name);
            if head.ends_with("void") {
                return None;
            }
            // A result with type arguments of its own, or an array, says too little.
            let result = self.returns.get(&method).copied().filter(|result| {
                !head.trim_end_matches('?').ends_with("[]")
                    && !self.is_type_variable(symbol.file, result)
                    && !type_variables(signature).contains(result)
                    && !csharp_variables(signature, name).contains(result)
            });
            Some(result.map(|result| {
                let scope = Some(method - self.base[symbol.file as usize]);
                let class = self.held_class(symbol.file, None, scope, result);
                // `public int? Count()`
                let written = head.rsplit([' ', '.']).next().unwrap_or_default();
                let marked = self.file_type(symbol.file) == Some(FileType::CSharp)
                    && written.strip_suffix('?') == Some(result);
                (if marked { written } else { result }, class)
            }))
        });
        let first = results.next()??;
        results.all(|result| result == Some(first)).then_some(first)
    }

    /// The type of a field of a class or of one above it.
    fn held_field(&self, class: u32, field: &str) -> Option<Held<'_>> {
        let mut classes = vec![class];
        let mut at = 0;
        while at < classes.len() {
            let class = classes[at];
            at += 1;
            if let Some(&name) = self.field_types.get(&(class, field)) {
                // `type:List<Row>` is a `List` here.
                let kept = name.strip_prefix(facts::FULL_TYPE_PREFIX);
                if kept.is_some_and(|kept| kept.contains('<') && kept.ends_with("[]")) {
                    return None;
                }
                let name = kept.map_or(name, |kept| kept.split('<').next().unwrap_or(kept));
                let file = self.symbols[class as usize].file;
                // The class below says what the type parameter of the one above is.
                if at > 1 && self.is_type_variable(file, name) {
                    return None;
                }
                let scope = Some(class - self.base[file as usize]);
                let plain = name.trim_end_matches('?');
                return Some((name, self.held_class(file, None, scope, plain)));
            }
            for &parent in self.supertypes.get(&class).into_iter().flatten() {
                if !classes.contains(&parent) {
                    classes.push(parent);
                }
            }
        }
        None
    }

    /// `T`, `E1` and in C# `TRow`: a type parameter, not a class.
    fn is_type_variable(&self, file: u32, name: &str) -> bool {
        let long = self.file_type(file) == Some(FileType::CSharp)
            && name
                .strip_prefix('T')
                .is_some_and(|rest| rest.starts_with(char::is_uppercase))
            && !self.types_by_name.contains_key(name);
        long || is_variable(name)
    }

    fn enclosing_type(&self, file: u32, scope: Option<u32>) -> Option<u32> {
        self.type_around(scope? + self.base[file as usize])
    }

    /// The type that a symbol is or stands in.
    fn type_around(&self, mut symbol: u32) -> Option<u32> {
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
    ) -> Option<Taking<'_>> {
        let candidate = &self.symbols[symbol as usize];
        let csharp = self.file_type(candidate.file) == Some(FileType::CSharp);
        let header = self.header(symbol);
        let colon = matches!(
            self.file_type(candidate.file),
            Some(FileType::Kotlin | FileType::Scala)
        );
        let stated = colon
            .then(|| colon_parameters(header, &candidate.name))
            .flatten();
        let parameters = if colon {
            stated
                .as_ref()
                .map(|list| list.iter().map(|&(_, written)| written).collect())
        } else if csharp {
            csharp_parameters(header, &candidate.name).map(|mut list| {
                // `store.Load(1)` of `Load(this Store store, int id)`
                if candidate.signature.contains("(this ")
                    && !self.names_class_of(reference, symbol)
                    && !list.is_empty()
                {
                    list.remove(0);
                }
                list
            })
        } else {
            parameters(header, &candidate.name)
        };
        let own = if csharp {
            csharp_variables(header, &candidate.name)
        } else if colon {
            colon_variables(header)
        } else {
            type_variables(header)
        };
        let taking = |fits, types, spare| Taking {
            symbol,
            fits,
            types,
            variables: own.clone(),
            spare,
            receiver: 0,
        };
        let Some(parameters) = parameters else {
            let unseen = vec![(UNSEEN, candidate.signature.as_str()); arguments.len()];
            return Some(taking(unseen, Vec::new(), false));
        };
        let mut variables = own.clone();
        if csharp && candidate.parent != NONE {
            let class = &self.symbols[candidate.parent as usize];
            variables.extend(csharp_variables(&class.signature, &class.name));
        }
        let spare =
            reference.arity != facts::NO_ARITY && parameters.len() > usize::from(reference.arity);
        if arguments.is_empty() {
            return Some(taking(Vec::new(), Vec::new(), spare));
        }
        let last = *parameters.last()?;
        // `f(name = x)` and `f(name: x)` need a parameter of that name.
        let known: Option<Vec<&str>> = match &stated {
            Some(list) => Some(list.iter().map(|&(name, _)| name).collect()),
            None if csharp && names.iter().any(Option::is_some) => {
                // The receiver of an extension method is no argument.
                csharp_names(header, &candidate.name).map(|mut list| {
                    list.drain(..list.len().saturating_sub(parameters.len()));
                    list
                })
            }
            None => None,
        };
        // The receiver of an extension method is no argument.
        let whole = parameter_list(header, &candidate.name, colon)
            .map(|mut list| {
                list.drain(..list.len().saturating_sub(parameters.len()));
                list
            })
            .filter(|list| list.len() == parameters.len());
        let place = |at: usize| match (names.get(at).copied().flatten(), &known) {
            (None, _) => Some(Some(at)),
            (Some(name), Some(list)) => list.iter().position(|known| *known == name).map(Some),
            (Some(_), None) => Some(None),
        };
        if let Some(whole) = whole.as_ref().filter(|_| names.iter().any(Option::is_some)) {
            // Named arguments leave out any parameter with a default value, but no other.
            let given: Vec<usize> = (0..arguments.len()).filter_map(|at| place(at)?).collect();
            let needed = |parameter: &str| {
                !(parameter.contains('=')
                    || ["params ", "vararg "]
                        .iter()
                        .any(|word| parameter.contains(word)))
            };
            let missing =
                |(at, parameter): (usize, &&str)| needed(parameter) && !given.contains(&at);
            if given.len() == arguments.len() && whole.iter().enumerate().any(missing) {
                return None;
            }
        }
        let types: Vec<&str> = whole.as_ref().map_or_else(Vec::new, |whole| {
            let last = whole.len().saturating_sub(1);
            (0..arguments.len())
                .filter_map(|at| whole.get(place(at)??.min(last)))
                .map(|parameter| written_type(parameter, colon))
                .collect()
        });
        let types = if types.len() == arguments.len() {
            types
        } else {
            Vec::new()
        };
        let kotlin = self.file_type(candidate.file) == Some(FileType::Kotlin);
        let passes = |argument: &Argument<'_>, parameter: &str, at: usize| {
            let whole = types.get(at).copied().unwrap_or_default();
            if *argument == Argument::Null && !whole.is_empty() && parameter != "?" {
                if whole.ends_with('?') {
                    return Some(POSSIBLE);
                }
                if kotlin && !own.contains(&whole) {
                    return None;
                }
            }
            self.passes(
                file,
                imports,
                reference,
                argument,
                (parameter, whole),
                symbol,
                &variables,
            )
        };
        let fits: Option<Vec<Fit<'_>>> = arguments
            .iter()
            .enumerate()
            .map(|(at, argument)| {
                let Some(place) = place(at)? else {
                    return Some((POSSIBLE, "?"));
                };
                match parameters.get(place) {
                    Some(parameter) if !parameter.ends_with("...") => {
                        Some((passes(argument, parameter, at)?, *parameter))
                    }
                    // Each further argument is an element, a single one may be the array.
                    _ if last.ends_with("...") => {
                        if *argument == Argument::Items {
                            return Some((ABOVE, last));
                        }
                        let element = last.trim_end_matches("...");
                        // `Handler<Row>...`
                        let element = element.split('<').next().unwrap_or(element);
                        if element == "?" {
                            let list = types.get(at).copied().unwrap_or_default();
                            let list = list.trim_start_matches("params ");
                            let array = list.ends_with("[]");
                            let head = simple(list.split('<').next().unwrap_or(list));
                            return match argument {
                                // `params ReadOnlySpan<Row> rows` takes such a value as it is.
                                Argument::Type(name, _) if csharp && !array && *name == head => {
                                    Some((SAME, last))
                                }
                                Argument::Type("ReadOnlySpan" | "Span", _) if csharp && array => {
                                    None
                                }
                                // `params IEnumerable<Row> rows` takes any such list, each kind of
                                // list also its elements.
                                Argument::Type(name, _)
                                    if csharp && array && name.ends_with("[]") =>
                                {
                                    let list = list.trim_end_matches('?');
                                    let item = list.strip_suffix("[]").unwrap_or(list);
                                    let item = item.trim_end_matches('?');
                                    let item = item.split('<').next().unwrap_or(item);
                                    let of = name.trim_end_matches("[]");
                                    if of == csharp_type(simple(item)) || of == "?" {
                                        Some((SAME, last))
                                    } else {
                                        (!is_primitive(of)).then_some((POSSIBLE, last))
                                    }
                                }
                                Argument::Type(..) | Argument::Function(_) if csharp => {
                                    let item = if array {
                                        list.trim_end_matches('?').strip_suffix("[]")
                                    } else {
                                        list.split_once('<').and_then(|(_, rest)| {
                                            rest.trim_end_matches('?').strip_suffix('>')
                                        })
                                    };
                                    let item = item.map(|item| item.trim_end_matches('?'))?;
                                    let head = if array { "?" } else { head };
                                    let whole =
                                        (head != "?").then(|| passes(argument, head, at)).flatten();
                                    let item = item.split('<').next().unwrap_or(item);
                                    let one = passes(argument, csharp_type(simple(item)), at);
                                    Some((whole.into_iter().chain(one).max()?, last))
                                }
                                _ => Some((POSSIBLE, last)),
                            };
                        }
                        let array = match argument {
                            Argument::Type(name, _) => name.strip_suffix("[]"),
                            _ => None,
                        };
                        let fit = match array {
                            Some(of) if csharp && of == element => SAME,
                            Some(of) if of == element || of == "?" => WRAPPED,
                            // Java passes any array of objects as the list, C# makes a list of it
                            // only where nothing else takes it.
                            Some(of) if element == "Object" && !is_primitive(of) => {
                                if csharp {
                                    POSSIBLE
                                } else {
                                    WRAPPED
                                }
                            }
                            // In C# the element decides like a parameter of its own.
                            _ if csharp => passes(argument, element, at)?,
                            _ => passes(argument, element, at)?.min(WRAPPED),
                        };
                        Some((fit, last))
                    }
                    _ => None,
                }
            })
            .collect();
        let mut fits = fits?;
        let bounds = if csharp && !own.is_empty() {
            constraints(header)
        } else {
            Vec::new()
        };
        for (variable, bounds) in bounds {
            for (at, argument) in arguments.iter().enumerate() {
                let written = types.get(at).copied().unwrap_or_default();
                if !type_words(written).any(|word| word == variable) {
                    continue;
                }
                let alone = type_words(written).eq([variable]) && !written.contains(['<', '[']);
                let met = |bound: &&str| {
                    alone
                        .then(|| {
                            self.variable_meets((file, imports, reference), argument, bound, symbol)
                                .or_else(|| {
                                    let passes = |to: &str| passes(argument, to, at);
                                    self.meets(argument, bound, symbol, passes)
                                })
                        })
                        .flatten()
                };
                let met: Vec<Option<bool>> = bounds.iter().map(met).collect();
                if met.contains(&Some(false)) {
                    return None;
                }
                if met.contains(&None) {
                    fits[at].0 = UNSEEN;
                }
            }
        }
        Some(taking(fits, types, spare))
    }

    /// Whether a type parameter at the place of a call is what `where T : IRow` asks for: only its
    /// own bounds say so, and one without bounds is nothing but an `object`.
    fn variable_meets(
        &self,
        (file, _, reference): Place<'_>,
        argument: &Argument<'_>,
        bound: &str,
        method: u32,
    ) -> Option<bool> {
        let Argument::Type(given, NONE) = *argument else {
            return None;
        };
        let name = simple(bound.split('<').next().unwrap_or(bound)).trim_end_matches('?');
        let home = self.symbols[method as usize].file;
        let scope = Some(method - self.base[home as usize]);
        let (wanted, _) = self.resolve_type(home, None, scope, name)?;
        let mut around = reference
            .scope
            .map(|scope| scope + self.base[file as usize]);
        while let Some(place) = around {
            let symbol = &self.symbols[place as usize];
            if csharp_variables(self.header(place), &symbol.name).contains(&given) {
                let own = constraints(self.header(place));
                let own = own.iter().filter(|(variable, _)| *variable == given);
                let mut bounds = own.flat_map(|(_, bounds)| bounds.iter());
                return Some(bounds.any(|bound| {
                    let name = simple(bound.split('<').next().unwrap_or(bound));
                    let class = self.held_class(file, None, reference.scope, name);
                    class != NONE
                        && self
                            .declaring_types(class)
                            .iter()
                            .any(|above| wanted.contains(above))
                }));
            }
            around = (symbol.parent != NONE).then_some(symbol.parent);
        }
        None
    }

    /// Whether a type of the project takes no `[first, second]` of C#: none of its parts and of
    /// the types above it can be counted through or names a list.
    fn holds_no_items(&self, file: u32, scope: u32, written: &str) -> bool {
        self.resolve_type(file, None, Some(scope), written)
            .is_some_and(|(types, _)| {
                types.iter().all(|&class| {
                    self.declaring_types(class).into_iter().all(|class| {
                        let signature = self.symbols[class as usize].signature.as_str();
                        let head = signature.split(['{', '(']).next().unwrap_or(signature);
                        let listed = ["Enumerable", "Collection", "List", "Set", "Dictionary"]
                            .iter()
                            .any(|word| head.contains(word));
                        !listed && self.members(class, "GetEnumerator").is_empty()
                    })
                })
            })
    }

    /// Whether an argument is what `where T : bound` asks of `T`; nothing where the project does not
    /// show it.
    fn meets(
        &self,
        argument: &Argument<'_>,
        bound: &str,
        method: u32,
        passes: impl Fn(&str) -> Option<u8>,
    ) -> Option<bool> {
        let bound = bound.trim_end_matches('?');
        let value = match argument {
            Argument::Type(name, class) => self.is_value(name, *class),
            _ => None,
        };
        let maybe = matches!(argument, Argument::Nullable(..));
        match bound {
            "notnull" | "default" => Some(true),
            "class" if maybe => Some(false),
            "class" => value.map(|value| !value),
            "struct" if maybe || *argument == Argument::Null => Some(false),
            "struct" => value,
            "unmanaged" => value.filter(|value| !value),
            "new()" => value.filter(|value| *value),
            _ => {
                let name = simple(bound.split('<').next().unwrap_or(bound));
                if let Argument::Type(given, NONE) = argument
                    && *given == "String"
                    && matches!(
                        name,
                        "IFormattable" | "ISpanFormattable" | "IUtf8SpanFormattable" | "INumber"
                    )
                {
                    return Some(false);
                }
                if let Argument::Type(given, NONE) = argument
                    && matches!(
                        name,
                        "IComparable"
                            | "IEquatable"
                            | "IFormattable"
                            | "ISpanFormattable"
                            | "IUtf8SpanFormattable"
                    )
                    && (DATES.contains(given)
                        || csharp_wider(given).is_some() && !matches!(*given, "char" | "boolean"))
                {
                    return Some(true);
                }
                let file = self.symbols[method as usize].file;
                let scope = Some(method - self.base[file as usize]);
                self.resolve_type(file, None, scope, name)?;
                match passes(name) {
                    None => Some(false),
                    // `IEntity<int>` is not every `IEntity<T>`.
                    Some(fit) => (fit > WRAPPED && !bound.contains('<')).then_some(true),
                }
            }
        }
    }

    /// Whether a type of C# holds a value, so that it is never `null`; nothing for one of a library
    /// whose name does not tell.
    pub(super) fn is_value(&self, name: &str, class: u32) -> Option<bool> {
        if class != NONE {
            let symbol = &self.symbols[class as usize];
            let head = before_type(&symbol.signature, &symbol.name);
            let stated = head.split_whitespace().any(|word| word == "struct");
            return Some(stated || matches!(symbol.kind, SymKind::Struct | SymKind::Enum));
        }
        if name.starts_with(['#', '(']) || is_primitive(name) || STRUCTS.contains(&name) {
            return Some(true);
        }
        let interface = name
            .strip_prefix('I')
            .is_some_and(|rest| rest.starts_with(char::is_uppercase));
        let class = interface
            || name.ends_with("[]")
            || is_platform(name)
            || delegate(name).is_some()
            || matches!(name, "Delegate" | "ValueType");
        class.then_some(false)
    }

    /// What `name?` of C# holds: a class can be nothing anyway.
    fn nullable<'t>(&self, name: &'t str, class: u32) -> Argument<'t> {
        match self.is_value(name, class) {
            Some(true) => Argument::Nullable(name, class),
            Some(false) => Argument::Type(name, class),
            None => Argument::Unknown,
        }
    }

    /// How well an argument fits a parameter, given by the name of its type and as it is written.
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
        (parameter, whole): (&str, &str),
        candidate: u32,
        variables: &[&str],
    ) -> Option<u8> {
        let primitive = |name: &str| PRIMITIVES.iter().find(|(plain, _)| *plain == name);
        let target_file = self.symbols[candidate as usize].file;
        let target_scope = candidate - self.base[target_file as usize];
        let csharp = self.file_type(target_file) == Some(FileType::CSharp);
        // `int?` of C#
        let (parameter, optional) = match parameter.strip_suffix('?') {
            Some(plain) if !plain.is_empty() => (plain, true),
            _ => (parameter, false),
        };
        // `jakarta.inject.Provider` of a library beside a `Provider` of the project
        let written = parameter;
        let parameter = if csharp {
            csharp_type(written)
        } else {
            simple(written)
        };
        let open = variables.contains(&parameter) || is_variable(parameter);
        // Whether the parameter is a value that has to be there.
        let filled = || {
            let class = self.held_class(target_file, None, Some(target_scope), written);
            let value = self.is_value(parameter, class);
            if optional || open { Some(false) } else { value }
        };
        let (given, class) = match argument {
            Argument::Unknown => return Some(POSSIBLE),
            Argument::Null if csharp => {
                return match filled() {
                    Some(true) => None,
                    Some(false) => Some(POSSIBLE),
                    // A type of a library can be a `struct`.
                    None => Some(UNSEEN),
                };
            }
            Argument::Null => return (!is_primitive(parameter)).then_some(POSSIBLE),
            Argument::Items => {
                let single = open
                    || is_primitive(parameter)
                    || matches!(parameter, "String" | "Object" | "Type")
                    || delegate(parameter).is_some();
                return (!single && !self.holds_no_items(target_file, target_scope, written))
                    .then_some(POSSIBLE);
            }
            Argument::Function(count) => {
                let takes = csharp
                    .then(|| {
                        delegate(parameter)
                            .or_else(|| self.declared_delegate(target_file, target_scope, written))
                    })
                    .flatten();
                if let Some(takes) = takes {
                    // `(a, b) => a` is no `Action<Row>`.
                    return count.is_none_or(|count| count == takes).then_some(ABOVE);
                }
                if self.file_type(target_file) == Some(FileType::Java)
                    && let Some(count) = count
                    && let Some(takes) = self.java_function(target_file, target_scope, written)
                {
                    // `() -> 1` is no `Function<Row, Page>`.
                    return (*count == takes).then_some(POSSIBLE);
                }
                let value = primitive(parameter).is_some()
                    || FINAL.contains(&parameter)
                    || csharp && STRUCTS.contains(&parameter)
                    || parameter == "Object"
                    || matches!(parameter, "List" | "Set" | "Map" | "Collection" | "KClass")
                    || parameter.ends_with("[]");
                // A lambda is no value of a class of the project.
                let class = !value && !open && {
                    self.resolve_type(target_file, None, Some(target_scope), written)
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
            Argument::Nullable(..) if csharp && filled() == Some(true) => return None,
            Argument::Type(name, class) | Argument::Nullable(name, class) => (*name, *class),
        };
        let language = self.file_type(file);
        let constant = given
            .strip_prefix('#')
            .and_then(|value| value.parse::<i128>().ok());
        let given = constant.map_or(given, |value| {
            number_type(value, language == Some(FileType::CSharp))
        });
        // `int` becomes `int?`, which `int?` is.
        let wraps = csharp
            && optional
            && matches!(argument, Argument::Type(..))
            && self.is_value(given, class) == Some(true);
        if csharp && open {
            // A span stands on the stack and is no type argument.
            return (!matches!(given, "Span" | "ReadOnlySpan")).then_some(GENERIC);
        }
        if csharp
            && matches!(parameter, "Enum" | "ValueType")
            && class != NONE
            && self.symbols[class as usize].kind == SymKind::Enum
        {
            return Some(ABOVE);
        }
        if csharp && given == "Span" && parameter == "ReadOnlySpan" {
            return Some(ABOVE);
        }
        // It is no `object` and implements nothing for others either.
        if csharp
            && matches!(given, "Span" | "ReadOnlySpan")
            && given != parameter
            && parameter != "?"
        {
            return None;
        }
        // No list of the platform but an array becomes a span.
        if csharp
            && matches!(parameter, "Span" | "ReadOnlySpan")
            && !given.ends_with("[]")
            && (given != "String" || parameter == "Span")
            && !matches!(given, "Span" | "ReadOnlySpan")
            && is_platform(given)
        {
            return None;
        }
        // `Action<Row>` is neither an `Action` nor an `Action<Row, int>`.
        if csharp && is_delegate(given) && (delegate(parameter).is_some() || given.contains('<')) {
            let same = given.split('<').next() == parameter.split('<').next()
                && (delegate(given) == delegate(parameter)
                    || !given.contains('<') && given != "Action");
            let any = matches!(parameter, "Object" | "?" | "Delegate" | "MulticastDelegate");
            return if same {
                Some(SAME)
            } else {
                any.then_some(POSSIBLE)
            };
        }
        // Nothing but a function becomes a delegate.
        let head = parameter.split('<').next().unwrap_or(parameter);
        if csharp
            && given != head
            && !matches!(given, "Object" | "Delegate" | "MulticastDelegate")
            && (delegate(parameter).is_some()
                || self
                    .declared_delegate(target_file, target_scope, written)
                    .is_some())
        {
            return None;
        }
        let delegate = csharp && head == given;
        let same = given == parameter
            && (csharp
                || primitive(given).is_some()
                || self.means_same(file, imports, reference, (given, class), candidate, written));
        if same || delegate {
            return Some(if wraps { WRAPPED } else { SAME });
        }
        // `Exception` is no `IFormatProvider`.
        if csharp
            && class == NONE
            && given.ends_with("Exception")
            && parameter != "ISerializable"
            && parameter
                .strip_prefix('I')
                .is_some_and(|rest| rest.starts_with(char::is_uppercase))
        {
            return None;
        }
        // `(Row) -> Unit` takes no value, a cut signature shows no type.
        if parameter == "Function" {
            return (given == "Object").then_some(POSSIBLE);
        }
        if parameter == "?" {
            return Some(POSSIBLE);
        }
        if parameter == "Object" || open {
            // Java unpacks an `Integer` only where nothing takes it as it is.
            let packed = language == Some(FileType::Java)
                && PRIMITIVES.iter().any(|(_, boxed)| *boxed == given);
            return Some(if packed { WRAPPED + 1 } else { POSSIBLE });
        }
        // A value of a type parameter is any class, but no number and no array.
        let named = self.types_by_name.contains_key(given);
        if class == NONE && !named && self.is_type_variable(file, given) {
            let closed = primitive(parameter).is_some()
                || FINAL.contains(&parameter)
                || parameter.ends_with("[]");
            return (!closed).then_some(POSSIBLE);
        }
        let numeric = primitive(given).is_some()
            || language == Some(FileType::CSharp) && csharp_wider(given).is_some();
        if numeric {
            let declared = self.resolve_type(target_file, None, Some(target_scope), written);
            let made = declared.is_some_and(|(types, _)| {
                // `0` is a value of every enum of C#.
                let zero = csharp && constant == Some(0);
                let listed = |&class: &u32| self.symbols[class as usize].kind == SymKind::Enum;
                zero && types.iter().any(listed) || self.converts(&[], given, &types, whole)
            });
            return number_fit(language, given, constant, parameter)
                .map(|fit| if wraps { fit.min(WRAPPED) } else { fit })
                .or_else(|| made.then_some(WRAPPED));
        }
        if csharp && class != NONE && self.converts(&[class], "", &[], parameter) {
            return Some(WRAPPED);
        }
        if csharp && csharp_wider(parameter).is_some() {
            // Only a type of a library that is not here can become a number.
            let known = class != NONE || given.ends_with("[]") || is_platform(given);
            return (!known).then_some(POSSIBLE);
        }
        if primitive(parameter).is_some() {
            // Only its own wrapper is unpacked.
            let (plain, _) = PRIMITIVES.iter().find(|(_, boxed)| *boxed == given)?;
            return (*plain == parameter).then_some(WRAPPED);
        }
        if given == "Object" || FINAL.contains(&parameter) {
            return None;
        }
        let (mut given, mut parameter) = (given, parameter);
        while let (Some(of), Some(to)) = (given.strip_suffix("[]"), parameter.strip_suffix("[]"))
            && of.ends_with("[]")
            && to.ends_with("[]")
        {
            (given, parameter) = (of, to);
        }
        match (given.strip_suffix("[]"), parameter.strip_suffix("[]")) {
            (None, None) => {}
            (Some("?"), Some(_)) => return Some(POSSIBLE),
            (Some(of), Some(to)) => {
                let to = if csharp {
                    csharp_type(to.trim_end_matches('?'))
                } else {
                    to
                };
                if of == to {
                    return Some(SAME);
                }
                if is_primitive(of) || is_primitive(to) {
                    return None;
                }
                let of = Argument::Type(of, NONE);
                let to = (to, "");
                return self.passes(file, imports, reference, &of, to, candidate, variables);
            }
            (Some(_), None) if csharp && !ARRAY.contains(&parameter) => {
                // A library can turn an array into a type of its own.
                let own = self.types_by_name.contains_key(parameter);
                return (!own).then_some(POSSIBLE);
            }
            (Some(_), None) => {
                let above = csharp || matches!(parameter, "Cloneable" | "Serializable");
                return above.then_some(ABOVE);
            }
            (None, Some(_)) => return None,
        }
        let known = if class == NONE {
            let known = self.resolve_type(file, Some(imports), reference.scope, given);
            known.map(|(types, _)| types)
        } else {
            Some(smallvec::smallvec![class])
        };
        if known.is_none()
            && let Some(above) = self.platform_types(file, given)
        {
            let fit = above.contains(&parameter).then_some(ABOVE);
            return fit.or_else(|| {
                let types = self
                    .resolve_type(target_file, None, Some(target_scope), written)?
                    .0;
                self.converts(&[], given, &types, whole).then_some(WRAPPED)
            });
        }
        let wanted = self.resolve_type(target_file, None, Some(target_scope), written);
        let wanted: Option<Ids> = wanted.map(|(wanted, _)| wanted);
        let made = csharp
            && wanted.as_deref().is_some_and(|wanted| {
                self.converts(known.as_deref().unwrap_or_default(), given, wanted, whole)
            });
        match (known, wanted) {
            // A class of the platform never extends one of the project.
            (None, Some(_)) if made => Some(WRAPPED),
            (None, Some(wanted)) => match imports.names.get(given) {
                Some(Target::External(library))
                    if library.is_empty()
                        || library.starts_with("java.")
                        || library.starts_with("javax.") =>
                {
                    None
                }
                // A class of code that is not here can extend one of the project.
                Some(Target::External(_)) => self.extensible(&wanted).then_some(POSSIBLE),
                _ => match self.types_by_name.get(given) {
                    // Several classes of the name: one of them has to fit.
                    Some(classes) => classes
                        .iter()
                        .any(|&class| self.inherits(&[class], parameter, Some(&wanted)).is_some())
                        .then_some(POSSIBLE),
                    None => (!is_platform(given) && self.extensible(&wanted)).then_some(POSSIBLE),
                },
            },
            // Several classes of the project have the name: one of them has to fit.
            (None, None) if !self.is_outside(imports, given) => {
                match self.types_by_name.get(given) {
                    Some(classes) => classes
                        .iter()
                        .any(|&class| self.inherits(&[class], written, None).is_some())
                        .then_some(POSSIBLE),
                    None => Some(POSSIBLE),
                }
            }
            (None, None) => Some(POSSIBLE),
            (Some(known), wanted) => self
                .inherits(&known, written, wanted.as_deref())
                .or_else(|| made.then_some(WRAPPED)),
        }
    }

    /// The number of parameters of `delegate bool Pick(Row row, int place)`.
    fn declared_delegate(&self, file: u32, scope: u32, name: &str) -> Option<usize> {
        let (types, _) = self.resolve_type(file, None, Some(scope), name)?;
        let [only] = types.as_slice() else {
            return None;
        };
        let header = self.header(*only);
        let states = header.split_whitespace().any(|word| word == "delegate");
        let list = parameter_list(header, &self.symbols[*only as usize].name, false);
        list.filter(|_| states).map(|list| list.len())
    }

    /// Whether other classes can stand below one of some types.
    fn extensible(&self, types: &[u32]) -> bool {
        types.iter().any(|&class| {
            let symbol = &self.symbols[class as usize];
            let head = before_type(&symbol.signature, &symbol.name);
            let closed = |word: &str| matches!(word, "final" | "record" | "sealed" | "static");
            !matches!(symbol.kind, SymKind::Enum | SymKind::Struct)
                && !head.split_whitespace().any(closed)
        })
    }

    /// Whether a class of C# declares that a type becomes another one without a cast: `from` is
    /// given by its classes or its name, `to` by its classes and as it is `written`, a number by
    /// that alone. A number and a class may be widened first, a number also behind it.
    fn converts(&self, from: &[u32], name: &str, to: &[u32], written: &str) -> bool {
        let mut above = from.to_vec();
        let mut at = 0;
        while let Some(&class) = above.get(at) {
            at += 1;
            for &parent in self.supertypes.get(&class).into_iter().flatten() {
                if !above.contains(&parent) {
                    above.push(parent);
                }
            }
        }
        // `Row` of `Result<Row>`
        let written = written.trim_end_matches('?');
        let arguments = written
            .split_once('<')
            .and_then(|(_, list)| list.strip_suffix('>'))
            .map(split_list)
            .unwrap_or_default();
        let widened = |from: &str, to: &str| {
            from == to || csharp_wider(from).is_some_and(|wider| wider.contains(&to))
        };
        above.iter().chain(to).any(|&class| {
            let symbol = &self.symbols[class as usize];
            let index = class - self.base[symbol.file as usize];
            let kind = facts::SourceIdentityKind::Conversions;
            let lines = self
                .surface(symbol.file)
                .and_then(|surface| surface.source_identity(kind, index));
            let named = |classes: &[u32], name: &str| {
                classes
                    .iter()
                    .any(|&class| self.symbols[class as usize].name.as_str() == name)
            };
            let variables = csharp_variables(&symbol.signature, &symbol.name);
            lines.into_iter().flat_map(str::lines).any(|line| {
                line.split_once('\t').is_some_and(|(before, behind)| {
                    // `implicit operator Result<T>(T value)`
                    let argument = variables.iter().position(|variable| *variable == before);
                    let argument = argument.and_then(|at| arguments.get(at));
                    let before = argument.map_or(before, |argument| {
                        csharp_type(simple(argument.split('<').next().unwrap_or(argument)))
                    });
                    let gives = if to.is_empty() {
                        widened(behind, written)
                    } else {
                        named(to, behind)
                    };
                    gives && (widened(name, before) || named(above.as_slice(), before))
                })
            })
        })
    }

    /// Whether an import of the file takes a name from a library.
    fn is_outside(&self, imports: &Imports, name: &str) -> bool {
        matches!(imports.names.get(name), Some(Target::External(_)))
    }

    /// Whether a type of an argument and a parameter of the same simple name are one type: both are
    /// the class of the project or neither is one.
    fn means_same(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        (given, class): (&str, u32),
        candidate: u32,
        written: &str,
    ) -> bool {
        if !self.types_by_name.contains_key(given) {
            return true;
        }
        let own = self.symbols[candidate as usize].file;
        let scope = Some(candidate - self.base[own as usize]);
        let wanted = self.resolve_type(own, None, scope, written);
        if class != NONE {
            return wanted.map_or(!is_packaged(written), |(types, _)| types.contains(&class));
        }
        let known = self.resolve_type(file, Some(imports), reference.scope, given);
        match (known, wanted) {
            (Some((known, _)), Some((wanted, _))) => known.iter().any(|it| wanted.contains(it)),
            (None, Some(_)) => !self.is_outside(imports, given),
            (Some(_), None) => !is_packaged(written),
            (None, None) => true,
        }
    }

    /// The types above one of the platform, where they are all known and the file does not take the
    /// name from another library.
    /// What a member of a type of the Java platform gives.
    fn platform_gives(
        &self,
        file: u32,
        class: u32,
        name: &str,
        step: &str,
    ) -> Option<&'static str> {
        #[cfg(feature = "lang-java")]
        if class == NONE && self.file_type(file) == Some(FileType::Java) {
            return self.java_result(file, name, step).or_else(|| {
                // `Thread.State.NEW`
                let nested = step.starts_with(char::is_uppercase) && !step.ends_with(')');
                self.java_type(file, name).filter(|_| nested)?;
                self.java_type(file, step).map(|it| it.name)
            });
        }
        let _ = (file, class, name, step);
        None
    }

    /// The number of parameters of a function that a parameter of Java takes.
    fn java_function(&self, file: u32, scope: u32, written: &str) -> Option<usize> {
        let written = written.split('<').next().unwrap_or(written);
        if let Some((types, _)) = self.resolve_type(file, None, Some(scope), written) {
            let &[class] = types.as_slice() else {
                return None;
            };
            let symbol = &self.symbols[class as usize];
            if symbol.kind != SymKind::Iface {
                return None;
            }
            let own = self.symbols[self.base[symbol.file as usize] as usize..].iter();
            let mut open = own
                .take_while(|it| it.file == symbol.file)
                .filter(|it| it.parent == class && it.kind.is_callable())
                .filter(|it| {
                    let head = before_name(&it.signature, &it.name);
                    let mut words = head.split_whitespace();
                    !words.any(|word| matches!(word, "default" | "static" | "private"))
                });
            let only = open.next().filter(|_| open.next().is_none())?;
            return parameters(&only.signature, &only.name).map(|list| list.len());
        }
        #[cfg(feature = "lang-java")]
        return self.java_type(file, written)?.functional;
        #[cfg(not(feature = "lang-java"))]
        None
    }

    fn platform_types(&self, file: u32, name: &str) -> Option<&'static [&'static str]> {
        let more: &[(&str, &[&str])] = match self.file_type(file) {
            Some(FileType::Java) => &JAVA_TYPES,
            Some(FileType::CSharp) => &CSHARP_TYPES,
            _ => &[],
        };
        #[cfg(feature = "lang-java")]
        if self.file_type(file) == Some(FileType::Java)
            && let Some(known) = self.java_type(file, name)
        {
            return Some(&known.above);
        }
        let imports = self.file_imports.get(file as usize);
        let imported = imports.and_then(|imports| imports.names.get(name));
        if matches!(imported, Some(Target::External(library)) if !library.is_empty()) {
            return None;
        }
        let mut known = INTERFACES.iter().chain(more);
        known
            .find(|(known, _)| *known == name)
            .map(|(_, above)| *above)
    }

    /// Whether a class of the project is the wanted type or has it above itself.
    fn inherits(&self, given: &[u32], parameter: &str, wanted: Option<&[u32]>) -> Option<u8> {
        let mut classes: Vec<(u32, u8)> = given.iter().map(|&class| (class, 0)).collect();
        let mut at = 0;
        let mut platform = false;
        // `jakarta.inject.Provider` is no `Provider` of the project.
        let library = is_packaged(parameter);
        let parameter = simple(parameter);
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
            // The parents of the project are known by their classes.
            let stated = if wanted.is_some() {
                Vec::new()
            } else if matches!(
                self.file_type(symbol.file),
                Some(FileType::CSharp | FileType::Kotlin)
            ) {
                csharp_parents(&symbol.signature)
            } else {
                stated_parents(&symbol.signature)
            };
            for name in stated {
                let project = |&parent: &u32| *self.symbols[parent as usize].name == *name;
                let project = parents.iter().any(project);
                // The parent stands one step above.
                if wanted.is_none() && name == parameter && !(library && project) {
                    return Some(above.saturating_sub(1).max(WRAPPED + 1));
                }
                if project {
                    continue;
                }
                // `class Row implements Closeable` is no `Reader`.
                match self.platform_types(symbol.file, name) {
                    Some(all) if wanted.is_none() && all.contains(&parameter) => {
                        return Some(above);
                    }
                    Some(_) => {}
                    None => platform = true,
                }
            }
            // `@interface Named` is an `Annotation`.
            if parameter == "Annotation"
                && wanted.is_none()
                && symbol.signature.contains("@interface ")
            {
                return Some(above);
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

/// The parameters of a method as they are written; `None` for a signature that was cut.
pub(super) fn parameter_list<'t>(
    signature: &'t str,
    name: &str,
    colon: bool,
) -> Option<super::Parts<'t>> {
    let open = crate::domain::places::places(signature, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '<', '[']))?;
    let open = list_open(signature, open)?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    let list = &signature[open + 1..close];
    Some(if colon {
        split_colon(list)
    } else {
        split_list(list)
            .into_iter()
            .map(without_attributes)
            .collect()
    })
}

/// Where the parameters start behind a name and its type parameters, `at` being right behind the
/// name: `Load<[Known(Rows)] T>(..)`.
fn list_open(signature: &str, at: usize) -> Option<usize> {
    let from = if signature[at..].starts_with('<') {
        super::chains::closing(signature.as_bytes(), at, b'<', b'>').unwrap_or(at)
    } else {
        at
    };
    Some(from + signature[from..].find('(')?)
}

/// `string text` of the C# parameter `[Localizable(false)] string text`.
fn without_attributes(parameter: &str) -> &str {
    let mut text = parameter.trim();
    while text.starts_with('[') {
        let Some(end) = super::chains::closing(text.as_bytes(), 0, b'[', b']') else {
            return text;
        };
        text = text[end + 1..].trim_start();
    }
    text
}

/// `Map<String, Row>` of `final Map<String, Row> rows` and `rows: Map<String, Row> = null`.
pub(super) fn written_type(parameter: &str, colon: bool) -> &str {
    let text = parameter.split(" = ").next().unwrap_or(parameter).trim();
    if colon {
        return text
            .split_once(':')
            .map_or(text, |(_, written)| written.trim());
    }
    if names_parameter(text) {
        text.trim_end_matches(|ch: char| !ch.is_whitespace() && !matches!(ch, '.' | '>' | ']'))
            .trim_end()
    } else {
        text
    }
}

/// The names in a type without the words that do not change it.
fn type_words(written: &str) -> impl Iterator<Item = &str> {
    written
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .filter(|word| {
            !matches!(
                *word,
                "" | "final" | "in" | "out" | "params" | "readonly" | "ref" | "scoped" | "this"
            )
        })
}

/// The number of type arguments of a C# call and the forms behind it: `<2>=String`.
fn counted(forms: &str) -> (usize, &str) {
    match stated_types(forms) {
        Some((types, forms)) => {
            let count = types.split(' ').next().unwrap_or(types);
            (count.parse().unwrap_or(0), forms)
        }
        None => (0, forms),
    }
}

/// `2 Row Map<Key,Cell>` and the forms behind it of `<2 Row Map<Key,Cell>>=String`.
pub(super) fn stated_types(forms: &str) -> Option<(&str, &str)> {
    forms.starts_with('<').then_some(())?;
    let close = super::chains::closing(forms.as_bytes(), 0, b'<', b'>')?;
    Some((&forms[1..close], &forms[close + 1..]))
}

/// Whether a type is written with its package: `jakarta.inject.Provider`, not `Map.Entry`.
fn is_packaged(name: &str) -> bool {
    name.contains('.') && name.starts_with(char::is_lowercase)
}

/// The modifiers in front of the name of a type.
fn before_type<'t>(signature: &'t str, name: &str) -> &'t str {
    let place = crate::domain::places::places(signature, name).map(|(at, _)| at);
    let mut place = place.filter(|&at| signature[..at].ends_with(' '));
    place.next().map_or("", |at| &signature[..at])
}

/// The modifiers and the result in front of the name of a method.
pub(super) fn before_name<'t>(signature: &'t str, name: &str) -> &'t str {
    crate::domain::places::places(signature, name)
        .find(|&(at, _)| {
            signature[..at].ends_with([' ', '.'])
                && signature[at + name.len()..].starts_with(['(', '<'])
        })
        .map_or("", |(at, _)| signature[..at].trim_end())
}

pub(super) fn is_primitive(name: &str) -> bool {
    PRIMITIVES.iter().any(|(plain, _)| *plain == name) || csharp_wider(name).is_some()
}

/// The numbers that a number of C# becomes without a cast, the best first; nothing for a name that
/// is no number of C# alone.
fn csharp_wider(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "sbyte" => &["short", "int", "long", "float", "double", "decimal"],
        "byte" => &[
            "short", "ushort", "int", "uint", "long", "ulong", "float", "double", "decimal",
        ],
        "short" => &["int", "long", "float", "double", "decimal"],
        "ushort" => &["int", "uint", "long", "ulong", "float", "double", "decimal"],
        "char" => &[
            "ushort", "int", "uint", "long", "ulong", "float", "double", "decimal",
        ],
        "int" => &["long", "float", "double", "decimal"],
        "uint" => &["long", "ulong", "float", "double", "decimal"],
        "long" | "ulong" => &["float", "double", "decimal"],
        "float" => &["double"],
        "double" | "decimal" => &[],
        _ => return None,
    })
}

/// How a number or truth value fits a parameter that is none of the types above all others.
/// `constant` is the value of a number in the text.
fn number_fit(
    language: Option<FileType>,
    given: &str,
    constant: Option<i128>,
    parameter: &str,
) -> Option<u8> {
    /// The types that a constant `int` or `long` of C# becomes, the best first.
    const CONSTANT: [&str; 10] = [
        "sbyte", "byte", "short", "ushort", "uint", "long", "ulong", "float", "double", "decimal",
    ];
    let boxed = PRIMITIVES.iter().find(|(plain, _)| *plain == given);
    let shared = matches!(parameter, "Comparable" | "Serializable")
        || parameter == "Number" && !matches!(given, "char" | "boolean");
    match language {
        Some(FileType::CSharp) => {
            let place = |types: &[&str]| types.iter().position(|wide| *wide == parameter);
            let narrowed = constant.filter(|_| matches!(given, "int" | "long"));
            let fit = if parameter == given {
                Some(SAME)
            } else if let Some(value) = narrowed {
                let holds = match parameter {
                    "sbyte" => i8::try_from(value).is_ok(),
                    "byte" => u8::try_from(value).is_ok(),
                    "short" => i16::try_from(value).is_ok(),
                    "ushort" => u16::try_from(value).is_ok(),
                    "uint" => u32::try_from(value).is_ok(),
                    "ulong" => u64::try_from(value).is_ok(),
                    _ => true,
                };
                let at = place(&CONSTANT).filter(|_| holds);
                at.map(|at| WIDER - at as u8)
            } else {
                csharp_wider(given)
                    .and_then(place)
                    .map(|at| WIDER - at as u8)
            };
            let other = matches!(
                parameter,
                "BigInteger"
                    | "Complex"
                    | "Half"
                    | "IComparable"
                    | "IConvertible"
                    | "IEquatable"
                    | "IFormattable"
                    | "Index"
                    | "ValueType"
                    | "nint"
                    | "nuint"
            );
            fit.or_else(|| other.then_some(POSSIBLE))
        }
        // Kotlin widens no value, only a number in the text takes the type that is asked for.
        Some(FileType::Kotlin) => {
            let target = PRIMITIVES.iter().find(|(_, boxed)| *boxed == parameter);
            let target = target.map_or(parameter, |(plain, _)| *plain);
            if parameter == given {
                Some(SAME)
            } else if boxed.is_some_and(|(_, boxed)| *boxed == parameter) {
                Some(WRAPPED)
            } else if constant.is_some_and(|value| match target {
                "byte" => i8::try_from(value).is_ok(),
                "short" => i16::try_from(value).is_ok(),
                "long" => true,
                _ => false,
            }) {
                Some(POSSIBLE + 1)
            } else {
                shared.then_some(POSSIBLE)
            }
        }
        _ => {
            let wider: &[&str] = match given {
                "byte" => &["short", "int", "long", "float", "double"],
                "short" | "char" => &["int", "long", "float", "double"],
                "int" => &["long", "float", "double"],
                "long" => &["float", "double"],
                "float" => &["double"],
                _ => &[],
            };
            if parameter == given {
                Some(SAME)
            } else if let Some(steps) = wider.iter().position(|wide| *wide == parameter) {
                Some(WIDER - steps as u8)
            } else if boxed.is_some_and(|(_, boxed)| *boxed == parameter) {
                Some(WRAPPED)
            } else {
                shared.then_some(POSSIBLE)
            }
        }
    }
}

/// Whether a type is one of the platform by its name, so that it is none of the project.
fn is_platform(name: &str) -> bool {
    name.ends_with("Exception")
        || name.ends_with("Error")
        || PRIMITIVES
            .iter()
            .any(|(plain, boxed)| [*plain, *boxed].contains(&name))
        || INTERFACES.iter().any(|(known, _)| *known == name)
        || JAVA_TYPES
            .iter()
            .chain(&CSHARP_TYPES)
            .any(|(known, _)| *known == name)
        || matches!(
            name,
            "Array"
                | "Annotation"
                | "Calendar"
                | "Constructor"
                | "Date"
                | "Duration"
                | "Field"
                | "GenericArrayType"
                | "Instant"
                | "LocalDate"
                | "LocalDateTime"
                | "Locale"
                | "Method"
                | "ParameterizedType"
                | "Thread"
                | "TypeVariable"
                | "WildcardType"
                | "System"
                | "CancellationToken"
                | "CultureInfo"
                | "DateOnly"
                | "DateTime"
                | "DateTimeOffset"
                | "Encoding"
                | "Enum"
                | "Guid"
                | "HashSet"
                | "ReadOnlySpan"
                | "Span"
                | "IEnumerable"
                | "Iterable"
                | "KClass"
                | "Map"
                | "MemoryStream"
                | "MutableList"
                | "MutableMap"
                | "MutableSet"
                | "Number"
                | "Object"
                | "Pair"
                | "Regex"
                | "Runnable"
                | "Stopwatch"
                | "Stream"
                | "StringBuffer"
                | "Task"
                | "TextWriter"
                | "Throwable"
                | "TimeSpan"
                | "Triple"
                | "Unit"
                | "Uri"
                | "Version"
                | "Void"
        )
}

/// The type of `c ? left : right`.
fn either<'t>(left: Argument<'t>, right: Argument<'t>) -> Argument<'t> {
    match (left, right) {
        _ if left == right => left,
        (Argument::Null, value @ Argument::Type(..))
        | (value @ Argument::Type(..), Argument::Null) => value,
        (Argument::Type(left, _), Argument::Type(right, _)) if left == right => {
            Argument::Type(left, NONE)
        }
        (Argument::Type(left, _), Argument::Type(right, _)) => {
            wider(left, right).map_or(Argument::Unknown, |name| Argument::Type(name, NONE))
        }
        _ => Argument::Unknown,
    }
}

/// The type of `a + b`: a string with one, else the wider number. Outside of Java and C# the first
/// operand has the operator: `rows + "x"` is a list, `letter + 1` a letter in Kotlin.
fn arithmetic<'t>(
    language: Option<FileType>,
    is_enum: impl Fn(u32) -> bool,
    parts: impl Iterator<Item = Argument<'t>>,
) -> Argument<'t> {
    let everywhere = matches!(language, Some(FileType::Java | FileType::CSharp));
    let csharp = language == Some(FileType::CSharp);
    let parts = parts.map(|part| match part {
        Argument::Type(name, class) => {
            let value = name.strip_prefix('#').and_then(|value| value.parse().ok());
            Argument::Type(
                value.map_or(name, |value| number_type(value, csharp)),
                class,
            )
        }
        part => part,
    });
    let parts: smallvec::SmallVec<[Argument<'_>; 4]> = parts.collect();
    let is = |part: &Argument<'_>, name: &str| matches!(part, Argument::Type(it, _) if *it == name);
    let text = Argument::Type("String", NONE);
    if parts.first().is_some_and(|part| is(part, "String")) {
        return text;
    }
    if parts.iter().any(|part| is(part, "String")) {
        return if everywhere { text } else { Argument::Unknown };
    }
    if language == Some(FileType::Kotlin) && parts.iter().any(|part| is(part, "char")) {
        let letter = parts.first().is_some_and(|part| is(part, "char"))
            && parts[1..].iter().all(|part| is(part, "int"));
        return if letter {
            Argument::Type("char", NONE)
        } else {
            Argument::Unknown
        };
    }
    // `level + 1` is a level.
    if let Some(&Argument::Type(name, class)) = parts
        .iter()
        .find(|part| matches!(part, Argument::Type(_, class) if csharp && is_enum(*class)))
        && parts.iter().filter(|part| !is(part, "int")).count() == 1
    {
        return Argument::Type(name, class);
    }
    let number = parts.iter().try_fold("int", |known, part| match part {
        Argument::Type(name, _) => wider(known, name),
        _ => None,
    });
    number.map_or(Argument::Unknown, |name| Argument::Type(name, NONE))
}

/// The type of an operation on two numbers.
fn wider(left: &str, right: &str) -> Option<&'static str> {
    const ORDER: [&str; 4] = ["int", "long", "float", "double"];
    let place = |name: &str| {
        let boxed = PRIMITIVES.iter().find(|(_, boxed)| *boxed == name);
        match boxed.map_or(name, |(plain, _)| *plain) {
            "byte" | "short" | "char" => Some(0),
            plain => ORDER.iter().position(|wide| *wide == plain),
        }
    };
    ORDER.get(place(left)?.max(place(right)?)).copied()
}

/// What `[OverloadResolutionPriority(1)]` states.
fn priority(signature: &str) -> i32 {
    signature
        .split_once("OverloadResolutionPriority(")
        .and_then(|(_, rest)| rest.split(')').next()?.trim().parse().ok())
        .unwrap_or(0)
}

/// Methods of a class of Java or .NET that give an object of it.
fn is_factory(step: &str) -> bool {
    matches!(
        step,
        "getInstance()" | "of()" | "allOf()" | "noneOf()" | "copyOf()" | "now()"
    )
}

/// `Row` of `type:List<Row>` and `type:Dictionary<string,Row>`, what `rows[0]` gives.
fn list_item(written: &str) -> Option<&str> {
    let written = written.strip_prefix(facts::FULL_TYPE_PREFIX)?;
    let (name, arguments) = crate::domain::type_text::parts(written);
    let indexed = match simple(name) {
        "Dictionary" | "IDictionary" | "IReadOnlyDictionary" | "SortedDictionary" => 2,
        "Collection" | "IList" | "IReadOnlyList" | "ImmutableArray" | "ImmutableList" | "List"
        | "ReadOnlyCollection" => 1,
        _ => return None,
    };
    let item = arguments.last().filter(|_| arguments.len() == indexed)?;
    item.chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
        .then_some(*item)
}

/// Whether a class of the platform holds items that it counts.
fn is_list(class: &str) -> bool {
    matches!(
        class,
        "ArrayList"
            | "Collection"
            | "Deque"
            | "Dictionary"
            | "HashMap"
            | "HashSet"
            | "ICollection"
            | "IDictionary"
            | "IEnumerable"
            | "IList"
            | "IReadOnlyCollection"
            | "IReadOnlyDictionary"
            | "IReadOnlyList"
            | "LinkedHashMap"
            | "LinkedList"
            | "List"
            | "Map"
            | "Queue"
            | "Set"
            | "Stack"
    )
}

/// The type of a step on a class of the platform, which the project cannot show.
fn platform_result(class: &str, step: &str) -> Option<&'static str> {
    let failure = class == "Throwable" || class.ends_with("Exception") || class.ends_with("Error");
    let Some(method) = step.strip_suffix("()") else {
        return match (class, step) {
            ("String", "Length") => Some("int"),
            ("int" | "long", "MaxValue" | "MinValue") => {
                Some(if class == "int" { "int" } else { "long" })
            }
            (_, "Count") if is_list(class) => Some("int"),
            (
                "double" | "float",
                "NaN" | "PositiveInfinity" | "NegativeInfinity" | "Epsilon" | "MaxValue"
                | "MinValue",
            ) => Some(if class == "double" { "double" } else { "float" }),
            ("decimal", "MaxValue" | "MinValue" | "One" | "Zero" | "MinusOne") => Some("decimal"),
            ("byte", "MaxValue" | "MinValue") => Some("byte"),
            ("short", "MaxValue" | "MinValue") => Some("short"),
            ("uint", "MaxValue" | "MinValue") => Some("uint"),
            ("ulong", "MaxValue" | "MinValue") => Some("ulong"),
            ("Math", "PI" | "E") => Some("double"),
            ("Console", "Out" | "Error") => Some("TextWriter"),
            ("Encoding", "UTF8" | "ASCII" | "Unicode" | "Default" | "Latin1") => Some("Encoding"),
            (_, "Message") if failure => Some("String"),
            _ => None,
        };
    };
    let wrapper = PRIMITIVES.iter().find(|(_, boxed)| *boxed == class);
    let number = wrapper.is_some()
        || matches!(
            class,
            "Number" | "AtomicInteger" | "AtomicLong" | "BigDecimal" | "BigInteger"
        );
    Some(match (class, method) {
        (_, "byteValue") if number => "byte",
        (_, "shortValue") if number => "short",
        (_, "intValue") if number => "int",
        (_, "longValue") if number => "long",
        (_, "floatValue") if number => "float",
        (_, "doubleValue") if number => "double",
        (_, "valueOf") if let Some((_, boxed)) = wrapper => *boxed,
        ("Integer", "parseInt") | ("int", "Parse") => "int",
        ("double", "Parse") => "double",
        ("boolean", "Parse") => "boolean",
        (_, "size" | "Count") if is_list(class) => "int",
        ("Long", "parseLong") => "long",
        ("Double", "parseDouble") => "double",
        ("Boolean", "parseBoolean" | "booleanValue") => "boolean",
        ("BigInteger", "valueOf") => "BigInteger",
        ("BigDecimal", "valueOf") => "BigDecimal",
        ("AtomicInteger" | "AtomicIntegerArray", "get" | "incrementAndGet" | "getAndIncrement") => {
            "int"
        }
        ("AtomicLong" | "AtomicLongArray", "get" | "incrementAndGet" | "getAndIncrement") => "long",
        ("AtomicBoolean", "get" | "getAndSet") => "boolean",
        (
            "String",
            "valueOf" | "format" | "join" | "concat" | "intern" | "repeat" | "replace"
            | "replaceAll" | "replaceFirst" | "strip" | "substring" | "toLowerCase" | "toUpperCase"
            | "trim" | "Concat" | "Format" | "Join" | "Replace" | "Substring" | "ToLower"
            | "ToLowerInvariant" | "ToUpper" | "ToUpperInvariant" | "Trim" | "TrimEnd"
            | "TrimStart",
        ) => "String",
        ("String", "charAt") => "char",
        ("String", "length" | "indexOf" | "lastIndexOf" | "IndexOf" | "LastIndexOf") => "int",
        (_, "getMessage" | "getLocalizedMessage") if failure => "String",
        ("Class", "getName" | "getSimpleName" | "getTypeName" | "getCanonicalName") => "String",
        ("Class", "getSuperclass" | "getComponentType" | "getEnclosingClass") => "Class",
        ("Class" | "Constructor" | "Field" | "Member" | "Method", "getDeclaringClass") => "Class",
        ("Annotation", "annotationType") => "Class",
        ("Currency", "getCurrencyCode") | ("ZoneId" | "ZoneOffset", "getId") => "String",
        ("ZoneOffset", "getTotalSeconds") => "int",
        ("InetAddress", "getHostAddress" | "getHostName") => "String",
        ("File", "getName" | "getPath" | "getAbsolutePath") => "String",
        ("ParameterizedType", "getActualTypeArguments") => "Type[]",
        ("Method" | "Field" | "Constructor" | "Class", "getAnnotations") => "Annotation[]",
        ("Principal" | "Thread", "getName") | ("URL", "toExternalForm") => "String",
        ("Arrays", "asList") | ("List", "of" | "copyOf") => "List",
        ("Collections", "emptyList" | "singletonList" | "unmodifiableList") => "List",
        ("Collections", "emptySet" | "singleton" | "unmodifiableSet")
        | ("Set", "of" | "copyOf") => "Set",
        ("Collections", "emptyMap" | "singletonMap" | "unmodifiableMap") | ("Map", "of") => "Map",
        (_, "hashCode" | "GetHashCode") => "int",
        (_, "equals" | "Equals") => "boolean",
        _ => return None,
    })
}

/// The number of parameters of a delegate type: `Action<Row, int>`, `Expression<Func<Row, int>>`.
fn delegate(parameter: &str) -> Option<usize> {
    let written = parameter.strip_prefix("Expression<").unwrap_or(parameter);
    let (name, types) = match written.split_once('<') {
        Some((name, rest)) => {
            let close = super::chains::closing(written.as_bytes(), name.len(), b'<', b'>')?;
            let types = rest.get(..close.checked_sub(name.len() + 1)?)?;
            (name, split_list(types).len())
        }
        None => (written, 0),
    };
    match name {
        "Action" | "Predicate" => Some(types),
        // The last one is the result.
        "Func" => types.checked_sub(1),
        _ => None,
    }
}

/// The words for a type that Java and C# share here.
fn shared_name(csharp: bool, name: &str) -> &str {
    if csharp { csharp_type(name) } else { name }
}

/// The parameter a form is for and the form itself: `name:=String`.
fn named(form: &str) -> (Option<&str>, &str) {
    match form.split_once(':') {
        Some((name, form)) => (Some(name), form),
        None => (None, form),
    }
}

/// `Store` of `Load(this Store store, int id)`, the type that a method of C# extends.
fn csharp_extended<'t>(signature: &'t str, name: &str) -> Option<&'t str> {
    let first = *parameter_list(signature, name, false)?.first()?;
    first.strip_prefix("this ")?;
    csharp_parameters(signature, name)?.first().copied()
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
    let open = crate::domain::places::places(signature, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '[']))?;
    let open = list_open(signature, open)?;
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
            // `Int?` takes `null`, `Int` does not.
            let nullable = written[end..].starts_with('?');
            let boxed = PRIMITIVES.iter().find(|(plain, _)| *plain == class);
            let class = boxed
                .filter(|_| nullable)
                .map_or(class, |(_, boxed)| *boxed);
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
fn split_colon(list: &str) -> super::Parts<'_> {
    let (mut depth, mut start, mut before) = (0_i32, 0, ' ');
    let mut parts = super::Parts::new();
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
pub(super) fn simple(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// The names of the parameter types of a method without type arguments, `String...` for the
/// last of a variable number; `None` for a signature that was cut.
fn parameters<'t>(signature: &'t str, name: &str) -> Option<Vec<&'t str>> {
    let open = crate::domain::places::places(signature, name)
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
    split_list(list)
        .into_iter()
        // `Row this` states the type of the receiver.
        .filter(|parameter| !parameter.ends_with(" this"))
        .map(parameter_type)
        .collect()
}

/// `String` of `final @Nullable String name`, `Map` of `Map<String, Row> rows`, `a.b.Row` of
/// `a.b.Row row`.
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
    if text.ends_with(']') {
        // `int a[]`: the brackets behind the name do not stand with the type.
        return None;
    }
    let head = text.trim_end_matches(|ch: char| !ch.is_whitespace() && ch != '.');
    if head.is_empty() {
        return None;
    }
    let written = head.trim_end();
    if written.ends_with("...") {
        // `String... rest`: the dots stay with the type.
        let plain = written.trim_end_matches('.');
        let start = plain[..plain.find('<').unwrap_or(plain.len())]
            .rfind([' ', '.'])
            .map_or(0, |at| at + 1);
        return Some(&written[start..]);
    }
    let end = written.find('<').unwrap_or(written.len());
    let array = written.ends_with("[]") && end < written.len();
    if array {
        return None;
    }
    Some(&written[..end])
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
    if text.ends_with("...") {
        return Some(&text[text[..end].rfind('.').map_or(0, |at| at + 1)..]);
    }
    (!text.ends_with("[]")).then(|| simple(&text[..end]))
}

/// `Row...` of `a.b.Row...`
fn simple_type(text: &str) -> &str {
    let plain = text.trim_end_matches("...");
    &text[plain.rfind('.').map_or(0, |at| at + 1)..]
}

/// The type parameters that a method declares: `<T, E extends Row> T of(...)`.
pub(super) fn type_variables(signature: &str) -> Vec<&str> {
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
    let open = crate::domain::places::places(signature, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '<']))?;
    let open = list_open(signature, open)?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    split_list(&signature[open + 1..close])
        .into_iter()
        .map(|parameter| {
            let mut text = without_attributes(parameter).split(" =").next()?.trim();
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
            let marked = written;
            let nullable = written.ends_with('?');
            let written = written.trim_end_matches('?');
            if list {
                let element = written.strip_suffix("[]").unwrap_or("?");
                return Some(match element.trim_end_matches('?') {
                    "string" => "String...",
                    "object" => "Object...",
                    _ => "?...",
                });
            }
            if written.ends_with("[]") {
                return (!written.contains('<')).then_some(written);
            }
            // The type arguments of a delegate count its parameters.
            if delegate(written).is_some() {
                return Some(written);
            }
            let end = written.find('<').unwrap_or(written.len());
            let class = csharp_type(simple(&written[..end]));
            // `int?` takes `null`, `int` does not.
            if nullable && end == written.len() && !matches!(class, "String" | "Object") {
                return Some(simple(marked));
            }
            Some(class)
        })
        .collect()
}

/// The type parameters of a C# method with what `where` asks of them.
pub(super) fn constraints(signature: &str) -> Vec<(&str, super::Parts<'_>)> {
    let clauses = signature.split(" where ").skip(1);
    clauses
        .filter_map(|clause| clause.split_once(':'))
        .map(|(variable, bounds)| {
            let bounds = bounds.split(" =>").next().unwrap_or(bounds);
            (variable.trim(), split_list(bounds))
        })
        .collect()
}

/// The names of the parameters of a C# method; `None` where a long signature lost them.
fn csharp_names<'t>(signature: &'t str, name: &str) -> Option<Vec<&'t str>> {
    let open = crate::domain::places::places(signature, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '<']))?;
    let open = list_open(signature, open)?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    split_list(&signature[open + 1..close])
        .into_iter()
        .map(|parameter| {
            let text = parameter.split(" =").next()?.trim();
            let shown = text
                .trim_start_matches("this ")
                .trim_start_matches("params ");
            names_parameter(shown)
                .then(|| shown.rsplit(' ').next())
                .flatten()
        })
        .collect()
}

/// The type parameters behind a name: `Send<TRow>(TRow row)`, `class Row<T>`.
pub(super) fn csharp_variables<'t>(signature: &'t str, name: &str) -> Vec<&'t str> {
    // `class Builder extends Row.Builder<Builder>` has none itself.
    let parents = [" extends ", " implements ", " : "];
    let ends = parents.iter().filter_map(|word| signature.find(word)).min();
    let open = crate::domain::places::places(signature, name)
        .map(|(at, _)| at + name.len())
        .take_while(|&at| ends.is_none_or(|end| at <= end))
        .find(|&at| signature[at..].starts_with('<'));
    let Some(open) = open else {
        return Vec::new();
    };
    let Some(close) = super::chains::closing(signature.as_bytes(), open, b'<', b'>') else {
        return Vec::new();
    };
    split_list(&signature[open + 1..close])
        .into_iter()
        .filter_map(|part| {
            // `in T` of C#, `T extends Row` of Java
            let name = without_attributes(part).split(" extends ").next()?;
            name.split_whitespace().next_back()
        })
        .collect()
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

/// The names behind `extends` and `implements`, without type arguments and bounds:
/// `class Real<K extends Key> extends Base<Provider<K>>` is no `Provider`.
fn stated_parents(signature: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let (mut depth, mut start, mut states) = (0_usize, None, false);
    for (at, ch) in signature.char_indices().chain([(signature.len(), ' ')]) {
        let inside = ch.is_alphanumeric() || matches!(ch, '_' | '.' | '$');
        if inside && depth == 0 {
            start = start.or(Some(at));
            continue;
        }
        if let Some(from) = start.take() {
            match &signature[from..at] {
                "extends" | "implements" => states = true,
                "permits" => return names,
                name if states => names.push(simple(name)),
                _ => {}
            }
        }
        match ch {
            '<' | '(' => depth += 1,
            '>' | ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    names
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
        let signature = "void Of(this Row row, Action<int, Row<A>> done, string? name = null)";
        assert_eq!(
            csharp_parameters(signature, "Of"),
            Some(vec!["Row", "Action<int, Row<A>>", "String"])
        );
        assert_eq!(
            csharp_names(signature, "Of"),
            Some(vec!["row", "done", "name"])
        );
        assert_eq!(csharp_names("void Of(this Row, string? = …)", "Of"), None);
        for (parameter, expected) in [
            ("Action", Some(0)),
            ("Action<int, Row<A, B>>", Some(2)),
            ("Func<Row, int>", Some(1)),
            ("Expression<Func<Row, int, bool>>", Some(2)),
            ("Row<int>", None),
        ] {
            assert_eq!(delegate(parameter), expected, "{parameter}");
        }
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
                Some(vec!["java.util.Map", "int[]"]),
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
            ["B", "D"]
        );
        assert_eq!(
            stated_parents("@A(b) class A<T extends E<T>> extends B.C<D<T>, F> implements G<H>, I"),
            ["C", "G", "I"]
        );
        for (parameter, colon, expected) in [
            (
                "final Map<String, Row> rows",
                false,
                "final Map<String, Row>",
            ),
            ("this Store<A> store = null", false, "this Store<A>"),
            ("Action<Row, int>", false, "Action<Row, int>"),
            ("rows: List<Row> = null", true, "List<Row>"),
        ] {
            assert_eq!(written_type(parameter, colon), expected, "{parameter}");
        }
    }

    /// A signature can be cut anywhere and hold letters of several bytes.
    #[test]
    fn any_signature_is_read() {
        let code = "[É(é)] public <É, Ü extends Ö> é.Ä<É>[] é<Ü, Ö>(this final @É(ü) ä.Ö<É>\u{3000}é, params É?[] ü = é, \
                    Action<Ä, Ö>? ö, é: (Ä) -> É, É... é, Ä[]) : é.Ö<Ü>, É where É : Ö extends Ä implements é.Ü {";
        for (cut, _) in code.char_indices() {
            for text in [&code[..cut], &code[cut..]] {
                let _ = (parameters(text, "é"), csharp_parameters(text, "é"));
                let _ = (csharp_names(text, "é"), colon_parameters(text, "é"));
                let _ = (csharp_variables(text, "é"), colon_variables(text));
                let _ = (type_variables(text), extended(text, "é"));
                let _ = (csharp_parents(text), stated_parents(text));
                let _ = (before_name(text, "é"), delegate(text), counted(text));
            }
        }
    }
}
