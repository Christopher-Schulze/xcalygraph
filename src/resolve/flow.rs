//! Values of Java, C# and Dart with the arguments of their types: what `rows.get(0)`, the next call of a
//! chain, the parameter of a lambda or `injector.getInstance(Row.class)` gives.
//!
//! A value is written as a type whose classes of the project are `#7`, so that it means the same in
//! every file: `Map<String,#7<#9>>`, `#7[]`. An argument that nobody states is `?`.

use super::dart_flow;
use super::flow_expression;
use super::kotlin_flow;
use super::overloads::{before_name, simple, type_variables};
use super::swift_flow;
use super::{HashMap, Ids, Imports, Index, NONE, Outcome, Receiver, Target};
use crate::domain::facts::{self, Binding, Ref, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;
use crate::domain::name::Name;
use crate::domain::type_text::{head, last, list, parts};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// Classes above a class that are looked at, and steps from one value to the next.
const MOST: usize = 24;
/// References between a lambda and the call that takes it.
const FAR: usize = 400;

/// A call of the file in work: its reference, the call on whose result it is made and what it was
/// found to run.
#[derive(Clone)]
struct Call {
    reference: Ref,
    before: Option<u32>,
    targets: Ids,
}

/// What is known of the file in work. Only what is asked for is followed, and once.
#[derive(Default)]
struct Flow {
    calls: std::collections::BTreeMap<u32, Call>,
    values: HashMap<u32, Option<String>>,
    receivers: HashMap<u32, Option<String>>,
    /// Where the forms of the arguments of a call stand in the text that holds all.
    forms: Option<HashMap<u32, (usize, usize)>>,
    /// The places of the calls of a name, in the order of the source.
    named: HashMap<&'static str, Vec<u32>>,
    /// The classes above a value.
    above: HashMap<String, Rc<[String]>>,
    /// Local names with the arguments of their types, by their place.
    locals: Option<HashMap<(u32, &'static str), String>>,
    /// The extensions of C# that take a value.
    #[cfg(feature = "lang-csharp")]
    received: HashMap<super::dotnet_receivers::Asked, Rc<super::dotnet_receivers::Received>>,
}

thread_local! {
    static FLOW: RefCell<Flow> = RefCell::default();
}

/// Where a path stands: in the brackets of a call, behind `var row =`, in front of a call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Argument,
    Value,
    Receiver,
}

/// In front of the forms of a call whose lambdas are asked for what they take.
const ASKED: char = '!';

/// Whether the last type argument of a functional type is its result.
fn gives_its_last(head: &str) -> bool {
    matches!(
        head,
        "BiFunction"
            | "BinaryOperator"
            | "Callable"
            | "Converter"
            | "Func"
            | "Function"
            | "Supplier"
            | "UnaryOperator"
    )
}

/// Type parameters with what they stand for.
type Variables<'t> = Vec<(&'t str, String)>;

/// The class of a value.
pub(super) fn class_of(value: &str) -> Option<u32> {
    // Most values are none.
    value.trim_start().strip_prefix('#')?;
    head(value).strip_prefix('#')?.parse().ok()
}

/// What `foreach` gives of a value, and an index of a list.
pub(super) fn element(value: &str) -> Option<String> {
    if let Some(element) = value.strip_suffix("[]") {
        return known(element);
    }
    let (head, arguments) = parts(value);
    match arguments.as_slice() {
        [one] if is_list(head) => known(one),
        [key, value]
            if matches!(
                head,
                "Dictionary"
                    | "IDictionary"
                    | "IReadOnlyDictionary"
                    | "ConcurrentDictionary"
                    | "SortedDictionary"
            ) =>
        {
            Some(format!("KeyValuePair<{key},{value}>"))
        }
        [key, value] if head.ends_with("Map") => Some(format!("Entry<{key},{value}>")),
        [_, item] if head.ends_with("Grouping") => known(item),
        _ => None,
    }
}

/// `Row` of `Task<Row>`, which `await` waits for; any other value stays.
pub(super) fn waited(value: String) -> Option<String> {
    let (head, arguments) = parts(&value);
    match arguments.as_slice() {
        [one] if matches!(head, "Task" | "ValueTask") => known(one),
        [] if matches!(head, "Task" | "ValueTask") => None,
        _ => Some(value),
    }
}

pub(super) fn known(value: &str) -> Option<String> {
    (!value.is_empty() && value != "?").then(|| value.to_owned())
}

/// The second part of `(Row,int)` for 1.
fn tuple_part(value: &str, part: usize) -> Option<String> {
    let pair = ["KeyValuePair<", "Entry<", "Pair<", "Triple<"]
        .iter()
        .find_map(|head| value.strip_prefix(head));
    let inner = match pair {
        Some(pair) => pair.strip_suffix('>')?,
        None => value.strip_prefix('(')?.strip_suffix(')')?,
    };
    let part = *list(inner).get(part)?;
    known(part.split_once('=').map_or(part, |(_, value)| value))
}

/// Whether a type of the platform with one argument holds values of it in a row.
fn is_list(head: &str) -> bool {
    [
        "List",
        "Set",
        "Collection",
        "Iterable",
        "Queue",
        "Deque",
        "Stream",
        "Iterator",
        "Enumerable",
        "Array",
        "Stack",
        "Queryable",
        "Vector",
        "Bag",
    ]
    .iter()
    .any(|kind| head.ends_with(kind))
}

/// What a member of a type of the platform gives.
fn platform_member(value: &str, name: &str, call: bool) -> Option<String> {
    shared_member(value, name, call)
        .or_else(|| dart_flow::member(value, name))
        .or_else(|| kotlin_flow::member(value, name, None))
        .or_else(|| swift_flow::member(value, name, None))
}

/// The members of Java and C#, most of which Dart has too.
fn shared_member(value: &str, name: &str, call: bool) -> Option<String> {
    if let Some(of) = value.strip_suffix("[]") {
        return match (name, call) {
            ("clone", true) => Some(value.to_owned()),
            ("AsSpan", true) => Some(format!("Span<{of}>")),
            _ => list_member(value, of, name),
        };
    }
    let (head, arguments) = parts(value);
    if call && let Some(result) = flow_expression::applied(value, name) {
        return Some(result);
    }
    #[cfg(feature = "lang-csharp")]
    if arguments.is_empty()
        && let Some(result) = super::dotnet_receivers::member(head, name)
    {
        return Some(result.to_owned());
    }
    if call && let Some(result) = reflected(head, name) {
        return Some(result.to_owned());
    }
    match arguments.as_slice() {
        [one] if is_list(head) => list_member(value, one, name),
        [one] => {
            let gives = match head {
                "Optional" => matches!(name, "get" | "orElse" | "orElseThrow" | "orElseGet"),
                "Supplier" | "Provider" | "AtomicReference" | "ThreadLocal" | "WeakReference"
                | "SoftReference" | "Reference" | "Future" | "CompletableFuture" | "FutureTask" => {
                    matches!(name, "get" | "join" | "getAndSet" | "updateAndGet")
                }
                "Callable" => name == "call",
                "Class" => matches!(name, "cast" | "newInstance"),
                "Constructor" => name == "newInstance",
                "Lazy" | "Nullable" | "AsyncLocal" | "LinkedListNode" | "IOptions" => {
                    name == "Value"
                }
                "IOptionsMonitor" => name == "CurrentValue",
                "Task" | "ValueTask" => matches!(name, "Result" | "GetResult"),
                "TaskAwaiter" => name == "GetResult",
                _ => false,
            };
            let same = match head {
                "Optional" => matches!(name, "filter" | "or"),
                "Task" | "ValueTask" => matches!(name, "ConfigureAwait" | "GetAwaiter" | "AsTask"),
                _ => false,
            };
            if head == "Optional" && name == "stream" {
                return Some(format!("Stream<{one}>"));
            }
            if same {
                return Some(value.to_owned());
            }
            gives.then(|| known(one)).flatten()
        }
        [key, item] => match (head, name) {
            ("Entry" | "SimpleEntry" | "SimpleImmutableEntry", "getKey")
            | ("KeyValuePair", "Key") => known(key),
            ("Entry" | "SimpleEntry" | "SimpleImmutableEntry", "getValue")
            | ("KeyValuePair", "Value") => known(item),
            _ if head.ends_with("Map") => match name {
                "get" | "put" | "remove" | "getOrDefault" | "computeIfAbsent"
                | "computeIfPresent" | "putIfAbsent" | "compute" | "merge" | "replace" => {
                    known(item)
                }
                "keySet" | "navigableKeySet" => Some(format!("Set<{key}>")),
                "values" => Some(format!("Collection<{item}>")),
                "entrySet" => Some(format!("Set<Entry<{key},{item}>>")),
                "firstKey" | "lastKey" | "floorKey" | "ceilingKey" => known(key),
                "firstEntry" | "lastEntry" | "floorEntry" | "ceilingEntry" => {
                    Some(format!("Entry<{key},{item}>"))
                }
                _ => None,
            },
            _ if head.ends_with("Grouping") => {
                let list = format!("IEnumerable<{item}>");
                list_member(&list, item, name)
            }
            _ if head.ends_with("Dictionary") => match name {
                "GetValueOrDefault" | "GetOrAdd" | "AddOrUpdate" => known(item),
                "Values" => Some(format!("ICollection<{item}>")),
                "Keys" => Some(format!("ICollection<{key}>")),
                _ => {
                    let value = element(value)?;
                    list_member(&format!("IEnumerable<{value}>"), &value, name)
                }
            },
            _ => None,
        },
        _ => None,
    }
}

/// What the reflection of Java gives: `Row.class.getName()`.
fn reflected(head: &str, name: &str) -> Option<&'static str> {
    match (head, name) {
        ("Class", "getName" | "getSimpleName" | "getTypeName" | "getCanonicalName") => {
            Some("String")
        }
        ("Class", "getTypeParameters") => Some("TypeVariable[]"),
        ("Class", "getDeclaredField" | "getField") => Some("Field"),
        ("Class", "getDeclaredMethod" | "getMethod") => Some("Method"),
        ("Class" | "Field" | "Method", "getAnnotations" | "getDeclaredAnnotations") => {
            Some("Annotation[]")
        }
        ("Class", "getGenericSuperclass") => Some("Type"),
        ("Field", "getGenericType") | ("Method", "getGenericReturnType") => Some("Type"),
        _ => None,
    }
}

/// What a list of `one` gives.
fn list_member(value: &str, one: &str, name: &str) -> Option<String> {
    match name {
        "get"
        | "getFirst"
        | "getLast"
        | "removeFirst"
        | "removeLast"
        | "pop"
        | "peek"
        | "poll"
        | "element"
        | "take"
        | "next"
        | "previous"
        | "first"
        | "last"
        | "pollFirst"
        | "pollLast"
        | "peekFirst"
        | "peekLast"
        | "floor"
        | "ceiling"
        | "higher"
        | "lower"
        | "set"
        | "elementAt"
        | "First"
        | "FirstOrDefault"
        | "Single"
        | "SingleOrDefault"
        | "Last"
        | "LastOrDefault"
        | "ElementAt"
        | "ElementAtOrDefault"
        | "Dequeue"
        | "Peek"
        | "Pop"
        | "Find"
        | "FindLast"
        | "MinBy"
        | "MaxBy"
        | "FirstAsync"
        | "FirstOrDefaultAsync"
        | "SingleAsync"
        | "SingleOrDefaultAsync" => known(one),
        "iterator" | "listIterator" | "descendingIterator" => Some(format!("Iterator<{one}>")),
        "stream" | "parallelStream" => Some(format!("Stream<{one}>")),
        "findFirst" | "findAny" | "min" | "max" | "reduce" => Some(format!("Optional<{one}>")),
        "toList" | "subList" | "reversed" | "ToList" | "GetRange" | "FindAll" | "ToListAsync" => {
            Some(format!("List<{one}>"))
        }
        "ToArray" => Some(format!("{one}[]")),
        "filter" | "sorted" | "distinct" | "limit" | "skip" | "parallel" | "sequential"
        | "takeWhile" | "dropWhile" | "onClose" | "unordered" | "Where" | "OrderBy"
        | "OrderByDescending" | "ThenBy" | "ThenByDescending" | "Skip" | "Take" | "Reverse"
        | "Distinct" | "DistinctBy" | "Concat" | "Append" | "Prepend" | "Except" | "Union"
        | "Intersect" | "AsEnumerable" | "AsQueryable" | "AsReadOnly" | "SkipWhile"
        | "TakeWhile" | "ToHashSet" | "Order" | "DefaultIfEmpty" | "headSet" | "tailSet"
        | "subSet" | "GetEnumerator" | "ToImmutableArray" | "ToImmutableList" | "AsNoTracking"
        | "Include" | "ThenInclude" => Some(value.to_owned()),
        "Current" => known(one),
        _ => None,
    }
}

/// The parameter of a lambda that a method of the hosting packages of .NET takes.
fn hosting_lambda(name: &str, place: usize) -> Option<&'static str> {
    match (name, place) {
        ("AddLogging" | "ConfigureLogging", 0) => Some("ILoggingBuilder"),
        ("ConfigureServices" | "ConfigureTestServices", 0) | ("ConfigureServices", 1) => {
            Some("IServiceCollection")
        }
        _ => None,
    }
}

/// The parameter `place` of the lambda that a method of the platform takes on a value.
fn platform_lambda(value: &str, name: &str, place: usize) -> Option<String> {
    let (head, arguments) = parts(value);
    if let [key, item] = arguments.as_slice()
        && head.ends_with("Map")
    {
        let both = [*key, *item];
        return match name {
            "forEach" | "replaceAll" | "compute" | "computeIfPresent" | "map" | "removeWhere" => {
                known(both.get(place)?)
            }
            "computeIfAbsent" => known(key),
            "merge" => known(item),
            _ => None,
        };
    }
    let one = element(value).or_else(|| match arguments.as_slice() {
        [one] if matches!(head, "Optional" | "CompletableFuture" | "Task") => known(one),
        [one] if head == dart_flow::AWAITED && name == "then" => known(one),
        _ => None,
    })?;
    match name {
        _ if dart_flow::takes_element(name) => (place == 0).then_some(one),
        "forEach"
        | "forEachOrdered"
        | "filter"
        | "map"
        | "flatMap"
        | "anyMatch"
        | "allMatch"
        | "noneMatch"
        | "removeIf"
        | "mapToInt"
        | "mapToLong"
        | "mapToDouble"
        | "mapToObj"
        | "peek"
        | "takeWhile"
        | "dropWhile"
        | "ifPresent"
        | "ifPresentOrElse"
        | "thenApply"
        | "thenAccept"
        | "thenCompose"
        | "replaceAll"
        | "Where"
        | "Select"
        | "SelectMany"
        | "Any"
        | "All"
        | "Count"
        | "First"
        | "FirstOrDefault"
        | "Single"
        | "SingleOrDefault"
        | "Last"
        | "LastOrDefault"
        | "OrderBy"
        | "OrderByDescending"
        | "ThenBy"
        | "ThenByDescending"
        | "GroupBy"
        | "ToDictionary"
        | "ToLookup"
        | "Sum"
        | "Min"
        | "Max"
        | "Average"
        | "MinBy"
        | "MaxBy"
        | "ForEach"
        | "Find"
        | "FindAll"
        | "FindIndex"
        | "Exists"
        | "RemoveAll"
        | "TrueForAll"
        | "SkipWhile"
        | "TakeWhile"
        | "DistinctBy"
        | "ContinueWith"
        | "AnyAsync"
        | "FirstOrDefaultAsync" => (place == 0).then_some(one),
        "sorted" | "sort" | "min" | "max" | "reduce" | "Sort" => (place < 2).then_some(one),
        "Aggregate" => (place == 1).then_some(one),
        _ => None,
    }
}

/// The parameter `place` of a function of the platform: `Row` of `Consumer<Row>`.
fn function_parameter(value: &str, place: usize) -> Option<String> {
    let (head, arguments) = parts(value);
    let given = match head {
        "Function" | "Consumer" | "Predicate" | "ToIntFunction" | "ToLongFunction"
        | "ToDoubleFunction" | "UnaryOperator" => (place == 0).then_some(0)?,
        "BiFunction" | "BiConsumer" | "BiPredicate" | "ToIntBiFunction" => {
            (place < 2).then_some(place)?
        }
        "BinaryOperator" | "Comparator" | "Comparison" => (place < 2).then_some(0)?,
        "Action" => place,
        "Func" => (place + 1 < arguments.len()).then_some(place)?,
        "Expression" => return function_parameter(arguments.first()?, place),
        "EventHandler" => (place == 1).then_some(0)?,
        _ => return None,
    };
    known(arguments.get(given)?)
}

/// Forgets the calls of the file before.
pub(super) fn start() {
    FLOW.with_borrow_mut(|flow| *flow = Flow::default());
}

#[cfg(feature = "lang-csharp")]
pub(super) fn received(
    asked: &super::dotnet_receivers::Asked,
) -> Option<Rc<super::dotnet_receivers::Received>> {
    FLOW.with_borrow(|flow| flow.received.get(asked).cloned())
}

#[cfg(feature = "lang-csharp")]
pub(super) fn keep_received(
    asked: super::dotnet_receivers::Asked,
    received: Rc<super::dotnet_receivers::Received>,
) {
    FLOW.with_borrow_mut(|flow| flow.received.insert(asked, received));
}

/// Notes where each name is called, for calls in the order of the source.
fn note_calls<'r>(calls: impl Iterator<Item = &'r Ref>) {
    let mut named: HashMap<&'static str, Vec<u32>> = HashMap::default();
    for call in calls {
        named.entry(call.name.as_str()).or_default().push(call.byte);
    }
    FLOW.with_borrow_mut(|flow| flow.named = named);
}

/// The numbers of the references of a file with its calls in the order of the source, as
/// [`order_calls`] puts them.
#[cfg(feature = "lang-swift")]
pub(super) fn call_order(references: &[Ref]) -> Vec<usize> {
    let is_call = |&at: &usize| references[at].kind == facts::RefKind::Call;
    let mut calls: Vec<usize> = (0..references.len()).filter(is_call).collect();
    calls.sort_by_key(|&at| references[at].byte);
    note_calls(calls.iter().map(|&at| &references[at]));
    let mut calls = calls.into_iter();
    (0..references.len())
        .map(|at| match is_call(&at) {
            true => calls.next().unwrap_or(at),
            false => at,
        })
        .collect()
}

/// Puts the calls of a file in the order of the source, notes where each name is called and leaves every other reference in its
/// place: the types in the head of a method keep their order.
pub(super) fn order_calls(references: &mut [Ref]) {
    let is_call = |reference: &Ref| reference.kind == facts::RefKind::Call;
    let mut calls: Vec<Ref> = references
        .iter()
        .filter(|&it| is_call(it))
        .cloned()
        .collect();
    calls.sort_by_key(|call| call.byte);
    note_calls(calls.iter());
    let places = references.iter_mut().filter(|it| is_call(it));
    for (place, call) in places.zip(calls) {
        *place = call;
    }
}

/// Keeps what a call was found to run for the ones behind it.
pub(super) fn keep_call(reference: &Ref, before: Option<u32>, outcome: &Outcome) {
    let targets = match outcome {
        Outcome::Targets(targets, _) => targets.iter().map(|&(target, _)| target).collect(),
        _ => Ids::new(),
    };
    let call = Call {
        reference: reference.clone(),
        before,
        targets,
    };
    FLOW.with_borrow_mut(|flow| flow.calls.insert(reference.byte, call));
}

impl Index<'_> {
    /// Whether the values of a file are followed here.
    pub(super) fn has_flow(&self, file: u32) -> bool {
        matches!(
            self.file_type(file),
            Some(
                FileType::Java
                    | FileType::CSharp
                    | FileType::Dart
                    | FileType::Kotlin
                    | FileType::Swift
            )
        )
    }

    fn is_swift(&self, file: u32) -> bool {
        self.file_type(file) == Some(FileType::Swift)
    }

    pub(super) fn is_kotlin(&self, file: u32) -> bool {
        self.file_type(file) == Some(FileType::Kotlin)
    }

    /// Whether the name of a parameter stands in front of its type: `row: Row`.
    fn names_first(&self, file: u32) -> bool {
        self.is_kotlin(file) || self.is_swift(file)
    }

    /// The call `name` that a path at a reference means: the last one in front of a call, whose
    /// receiver the path is, else the first one behind the start of a value.
    fn called_near(reference: &Ref, name: &str) -> Option<u32> {
        FLOW.with_borrow(|flow| {
            let places = flow.named.get(name)?;
            let behind = places.partition_point(|&at| at < reference.byte);
            if places.get(behind) == Some(&reference.byte) {
                return Some(reference.byte);
            }
            if flow.calls.contains_key(&reference.byte) {
                return places.get(behind.checked_sub(1)?).copied();
            }
            places.get(behind).copied()
        })
    }

    /// The call `name` of a path that is made on the result of `before`: the first one behind the
    /// start of a value, the last one in front of the call whose receiver the path is.
    fn called_in(place: Place, byte: u32, before: Option<u32>, name: &str) -> Option<u32> {
        const NEAR: usize = 16;
        FLOW.with_borrow(|flow| {
            let places = flow.named.get(name)?;
            let made = |at: &&u32| flow.calls.get(at).is_some_and(|call| call.before == before);
            let found = if place == Place::Value {
                let first = places.partition_point(|&at| at < byte);
                places[first..].iter().take(NEAR).find(made)
            } else {
                let last = places.partition_point(|&at| at < byte);
                places[..last].iter().rev().take(NEAR).find(made)
            };
            found.copied()
        })
    }

    /// What the lambda or method gives that a call of Java or C# takes as its argument `argument`.
    fn argument_gives(
        &self,
        (file, imports, reference): (u32, &Imports, &Ref),
        argument: usize,
    ) -> Option<String> {
        let _guard = super::DepthGuard::enter()?;
        let name = format!("{}{argument}", facts::LAMBDA_RESULT);
        let line = self.written_at(file, reference.byte, &name)?;
        let path = line.splitn(3, ':').nth(2)?;
        let Some((class, method)) = path.split_once("::") else {
            return self.flow_placed(file, imports, reference, &line);
        };
        if matches!(class, "this" | "super") {
            return self.flow_bare((file, imports, reference), method, "");
        }
        let class = self.flow_type((file, reference.scope), class, &Vec::new(), 0)?;
        if method == "new" {
            return Some(class);
        }
        self.flow_call((file, imports, reference), &class, method, "")
    }

    /// What a method of the platform gives whose result its arguments decide: `rows.map(row ->
    /// row.page())`, `Task.Run(() => new Row())`, `List.of(row)`.
    fn flow_given(
        &self,
        place: (u32, &Imports, &Ref),
        value: &str,
        name: &str,
        forms: &str,
    ) -> Option<String> {
        let (file, imports, reference) = place;
        let (_, forms) = super::overloads::stated_types(forms).unwrap_or(("", forms));
        let form = |argument: usize| forms.split(',').nth(argument).filter(|it| !it.is_empty());
        let argument = |at: usize| self.flow_form(file, imports, reference, form(at)?);
        let gives = |at: usize| {
            self.argument_gives(place, at).or_else(|| {
                // `rows.Select(Convert)`
                let method = form(at)?.strip_prefix('@')?;
                let plain = !method.contains(['.', '(', '[']);
                plain.then(|| self.flow_bare(place, method, ""))?
            })
        };
        let any = |value: Option<String>| value.unwrap_or_else(|| "?".to_owned());
        let (head, arguments) = parts(value);
        if matches!(head, "IntStream" | "LongStream" | "DoubleStream") {
            return match name {
                "mapToObj" => Some(format!("Stream<{}>", gives(0)?)),
                "range" | "rangeClosed" | "of" | "filter" | "map" => Some(head.to_owned()),
                _ => None,
            };
        }
        if arguments.is_empty() {
            return match (head, name) {
                ("Collections", "max" | "min") => element(&argument(0)?),
                ("Collections", "unmodifiableList" | "synchronizedList" | "unmodifiableSet") => {
                    argument(0)
                }
                ("Task", "Run") => {
                    let given = gives(0)?;
                    let waits = parts(&given).0 == "Task";
                    Some(if waits {
                        given
                    } else {
                        format!("Task<{given}>")
                    })
                }
                ("Task" | "ValueTask", "FromResult") => Some(format!("Task<{}>", argument(0)?)),
                ("Task", "WhenAll") => {
                    let task = element(&argument(0)?)?;
                    Some(format!("Task<{}[]>", waited(task)?))
                }
                ("CompletableFuture", "supplyAsync") => {
                    Some(format!("CompletableFuture<{}>", gives(0)?))
                }
                ("CompletableFuture", "completedFuture") => {
                    Some(format!("CompletableFuture<{}>", argument(0)?))
                }
                ("Optional", "of" | "ofNullable") => Some(format!("Optional<{}>", argument(0)?)),
                ("Stream", "of") | ("List" | "Set", "of") => {
                    let one = argument(0)?;
                    let one = one.strip_suffix("[]").unwrap_or(&one);
                    Some(format!("{head}<{one}>"))
                }
                ("List" | "Set", "copyOf") => Some(format!("{head}<{}>", element(&argument(0)?)?)),
                ("Arrays", "asList" | "stream") => {
                    let one = argument(0)?;
                    let one = one.strip_suffix("[]").unwrap_or(&one);
                    let list = if name == "stream" { "Stream" } else { "List" };
                    Some(format!("{list}<{one}>"))
                }
                ("Collections", "singletonList" | "singleton") => {
                    Some(format!("List<{}>", argument(0)?))
                }
                ("Stream", "generate") => Some(format!("Stream<{}>", gives(0)?)),
                _ => None,
            };
        }
        if let (true, [_]) = (
            matches!(head, "Optional" | "CompletableFuture"),
            &arguments[..],
        ) {
            return match name {
                "map" | "thenApply" | "thenApplyAsync" => Some(format!("{head}<{}>", gives(0)?)),
                "flatMap" | "thenCompose" => gives(0),
                _ => None,
            };
        }
        let one = element(value)?;
        // `rows.flatMap(List::stream)`: the method of the platform on the item itself.
        let gives = |at: usize| {
            gives(at).or_else(|| {
                let line = self.written_at(
                    file,
                    reference.byte,
                    &format!("{}{at}", facts::LAMBDA_RESULT),
                )?;
                let (_, method) = line.split_once("::")?;
                self.flow_call(place, &one, method, "")
            })
        };
        let list = if value.ends_with("[]") || !head.starts_with("Stream") {
            "IEnumerable"
        } else {
            "Stream"
        };
        match name {
            "map" | "mapToObj" | "Select" => Some(format!("{list}<{}>", gives(0)?)),
            "flatMap" => Some(format!("{list}<{}>", element(&gives(0)?)?)),
            // `SelectMany(row => row.Pages, (row, page) => page)`
            "SelectMany" => match gives(1) {
                Some(given) => Some(format!("{list}<{given}>")),
                None => Some(format!("{list}<{}>", element(&gives(0)?)?)),
            },
            "Zip" => Some(format!("{list}<{}>", gives(1)?)),
            "Aggregate" if form(0).is_some() && form(1).is_none() => Some(one),
            "GroupBy" if form(0).is_some() && form(1).is_none() => {
                Some(format!("{list}<IGrouping<{},{one}>>", any(gives(0))))
            }
            "ToDictionary" if form(0).is_some() => {
                let held = if form(1).is_some() {
                    gives(1)?
                } else {
                    one.clone()
                };
                Some(format!("Dictionary<{},{held}>", any(gives(0))))
            }
            "ToLookup" if form(0).is_some() && form(1).is_none() => {
                Some(format!("Dictionary<{},IEnumerable<{one}>>", any(gives(0))))
            }
            "collect" => match form(0)?.strip_prefix('@')?.rsplit('.').next()? {
                "toList()" | "toUnmodifiableList()" => Some(format!("List<{one}>")),
                "toSet()" | "toUnmodifiableSet()" => Some(format!("Set<{one}>")),
                "joining()" => Some("String".to_owned()),
                _ => None,
            },
            _ => None,
        }
    }

    /// What the lambda of the call `name` at `byte` gives back, or of the first one behind it.
    fn lambda_given(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        name: &str,
    ) -> Option<String> {
        let _guard = super::DepthGuard::enter()?;
        let named = Self::called_near(reference, name)?;
        let line = self.written_at(file, named, facts::LAMBDA_RESULT)?;
        // `rows.map(\.page)` of Swift
        if let Some(keys) = line
            .splitn(3, ':')
            .nth(2)
            .and_then(|path| path.strip_prefix('\\'))
        {
            let mut value = self.flow_lambda((file, imports, reference), named, "last", 0)?;
            for key in keys.split('.') {
                value = self.flow_field(&value, key)?;
            }
            return Some(value);
        }
        self.flow_placed(file, imports, reference, &line)
    }

    /// The value that stands somewhere in a file: `120:7:cats.first()`, `120:7:=Cat`.
    fn flow_placed(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        line: &str,
    ) -> Option<String> {
        let mut parts = line.splitn(3, ':');
        let byte = parts.next()?.parse().ok()?;
        let line = parts.next()?.parse().ok()?;
        let path = parts.next()?;
        if let Some(written) = path.strip_prefix('=') {
            return self.flow_type((file, reference.scope), written, &Vec::new(), 0);
        }
        let inside = Ref {
            byte,
            line,
            ..reference.clone()
        };
        self.flow_item((file, imports, &inside), path)
    }

    /// The type of a local name with its arguments.
    pub(super) fn written_local(&self, file: u32, binding: &Binding) -> Option<String> {
        self.written_at(file, binding.value_byte, binding.name.as_str())
    }

    /// Whether the lambda at a place of a call of C# gives a value.
    pub(super) fn lambda_gives(&self, file: u32, call: u32, place: usize) -> Option<bool> {
        let name = format!("{}{place}", facts::LAMBDA_GIVES);
        self.written_at(file, call, &name).map(|gives| gives == "1")
    }

    pub(super) fn written_at(&self, file: u32, byte: u32, name: &str) -> Option<String> {
        let ready = FLOW.with_borrow(|flow| flow.locals.is_some());
        if !ready {
            let lines = self
                .facts(file)?
                .source_identity(facts::SourceIdentityKind::WrittenLocals, 0);
            let mut locals = HashMap::default();
            for line in lines.unwrap_or_default().lines() {
                let mut parts = line.split('\t');
                if let (Some(byte), Some(name), Some(written)) =
                    (parts.next(), parts.next(), parts.next())
                    && let Ok(byte) = byte.parse::<u32>()
                {
                    locals.insert((byte, Name::new(name).as_str()), written.to_owned());
                }
            }
            FLOW.with_borrow_mut(|flow| flow.locals = Some(locals));
        }
        FLOW.with_borrow(|flow| {
            let locals = flow.locals.as_ref()?;
            locals.get(&(byte, Name::new(name).as_str())).cloned()
        })
    }

    /// The forms of the arguments of a call (`SourceIdentityKind::CallArguments`).
    fn flow_forms(&self, file: u32, byte: u32) -> &str {
        let Some(text) = self
            .facts(file)
            .and_then(|facts| facts.source_identity(facts::SourceIdentityKind::CallArguments, 0))
        else {
            return "";
        };
        let range = FLOW.with_borrow_mut(|flow| {
            let forms = flow.forms.get_or_insert_with(|| {
                let mut forms = HashMap::default();
                let mut at = 0;
                for line in text.split_inclusive('\n') {
                    if let Some((byte, _)) = line.split_once('\t')
                        && let Ok(known) = byte.parse::<u32>()
                    {
                        forms.insert(known, (at + byte.len() + 1, at + line.trim_end().len()));
                    }
                    at += line.len();
                }
                forms
            });
            forms.get(&byte).copied()
        });
        range
            .and_then(|(from, to)| text.get(from..to))
            .unwrap_or_default()
    }

    /// The call `name()` inside of the brackets of the call at `outer`: a method can give back what
    /// it takes. Nothing where the arguments hold two such calls.
    fn inner_call(&self, file: u32, outer: u32, name: &str) -> Option<u32> {
        let called = format!("{name}()");
        let given = self.flow_forms(file, outer).split(',');
        if given.filter(|form| form.contains(&called)).count() != 1 {
            return None;
        }
        FLOW.with_borrow(|flow| {
            let places = flow.named.get(name)?;
            places
                .get(places.partition_point(|&at| at <= outer))
                .copied()
        })
    }

    /// The value in front of a call.
    fn call_receiver(&self, file: u32, imports: &Imports, byte: u32) -> Option<String> {
        if let Some(known) = FLOW.with_borrow(|flow| flow.receivers.get(&byte).cloned()) {
            return known;
        }
        let call = FLOW.with_borrow(|flow| flow.calls.get(&byte).cloned())?;
        let reference = &call.reference;
        let value = self.flow_receiver(file, imports, reference, call.before);
        FLOW.with_borrow_mut(|flow| flow.receivers.insert(byte, value.clone()));
        value
    }

    /// What a call gives.
    fn call_value(&self, file: u32, imports: &Imports, byte: u32) -> Option<String> {
        if let Some(known) = FLOW.with_borrow(|flow| flow.values.get(&byte).cloned()) {
            return known;
        }
        let call = FLOW.with_borrow(|flow| flow.calls.get(&byte).cloned())?;
        let _guard = super::DepthGuard::enter()?;
        let reference = &call.reference;
        let place = (file, imports, reference);
        let forms = self.flow_forms(file, byte);
        let receiver = self.call_receiver(file, imports, byte);
        let value = match (call.targets.as_slice(), receiver.as_deref()) {
            ([], Some(value)) => self.flow_call(place, value, &reference.name, forms),
            ([], None) => None,
            (targets, receiver) => self.flow_shared(place, targets, receiver, forms),
        };
        FLOW.with_borrow_mut(|flow| flow.values.insert(byte, value.clone()));
        value
    }

    /// The type parameters of a class or method, each standing for itself.
    pub(super) fn flow_variables(&self, symbol: u32) -> Vec<&str> {
        let record = &self.symbols[symbol as usize];
        let header = self.header(symbol);
        if record.kind.is_callable() && self.file_type(record.file) == Some(FileType::Java) {
            return type_variables(header);
        }
        if self.file_type(record.file) == Some(FileType::Dart) {
            return dart_flow::variables(header, &record.name);
        }
        if self.is_kotlin(record.file) || self.is_swift(record.file) {
            return kotlin_flow::variables(header, &record.name);
        }
        super::overloads::csharp_variables(header, &record.name)
    }

    /// A type as it is written in a file, with its classes by number.
    pub(super) fn flow_type(
        &self,
        (file, scope): (u32, Option<u32>),
        written: &str,
        variables: &Variables<'_>,
        depth: usize,
    ) -> Option<String> {
        if depth > 6 {
            return None;
        }
        let written = without_annotations(written);
        let shared = if self.is_swift(file) && !written.starts_with('#') {
            Cow::Owned(swift_flow::plain(written)?)
        } else {
            Cow::Borrowed(written)
        };
        let written = shared.as_ref();
        // `? extends Row`, `? super Row`
        let written = match written.strip_prefix('?') {
            Some(bound) if !written.starts_with("?.") => {
                let bound = bound.trim_start();
                bound
                    .strip_prefix("extends ")
                    .or_else(|| bound.strip_prefix("super "))
                    .map(without_annotations)?
            }
            _ => written,
        };
        let kotlin = self.is_kotlin(file);
        // `out Row` and `*` of Kotlin
        let written = match written
            .strip_prefix("out ")
            .or_else(|| written.strip_prefix("in "))
        {
            Some(plain) if kotlin => plain.trim_start(),
            _ => written,
        };
        if kotlin && let Some((result, types)) = kotlin_flow::function_type(written) {
            let types: Vec<String> = types
                .into_iter()
                .chain([result])
                .map(|written| {
                    self.flow_type((file, scope), written, variables, depth + 1)
                        .unwrap_or_else(|| "?".to_owned())
                })
                .collect();
            return Some(format!("Func<{}>", types.join(",")));
        }
        let mut written = written.trim_end_matches('?').trim_end();
        let mut arrays = String::new();
        // `Row... rows` of Java
        if let Some(one) = written.strip_suffix("...") {
            written = one.trim_end();
            arrays.push_str("[]");
        }
        while let Some(plain) = written.strip_suffix("[]") {
            written = plain.trim_end().trim_end_matches('?');
            arrays.push_str("[]");
        }
        if self.is_swift(file)
            && let Some(inner) = written.strip_prefix('(')
        {
            let parts: Vec<String> = list(inner.strip_suffix(')')?)
                .into_iter()
                .map(|part| {
                    let (name, part) = part.split_once('=').unwrap_or(("", part));
                    let value = self.flow_type((file, scope), part, variables, depth + 1);
                    let value = value.unwrap_or_else(|| "?".to_owned());
                    if name.is_empty() {
                        value
                    } else {
                        format!("{name}={value}")
                    }
                })
                .collect();
            return Some(format!("({})", parts.join(",")));
        }
        if let Some(inner) = written.strip_prefix('(') {
            // `(Row row, int)`
            let parts: Vec<String> = list(inner.strip_suffix(')')?)
                .into_iter()
                .map(|part| {
                    let named = part.rfind(' ').filter(|&at| list(&part[..at]).len() == 1);
                    let (part, name) =
                        named.map_or((part, ""), |at| (&part[..at], &part[at + 1..]));
                    let value = self
                        .flow_type((file, scope), part, variables, depth + 1)
                        .unwrap_or_else(|| "?".to_owned());
                    if name.is_empty() {
                        value
                    } else {
                        format!("{name}={value}")
                    }
                })
                .collect();
            return (parts.len() > 1).then(|| format!("({}){arrays}", parts.join(",")));
        }
        let written = written.strip_prefix("global::").unwrap_or(written);
        let dart = self.file_type(file) == Some(FileType::Dart);
        if dart && let Some((result, types)) = dart_flow::function_type(written) {
            let types: Vec<String> = types
                .into_iter()
                .chain([result])
                .map(|written| {
                    self.flow_type((file, scope), written, variables, depth + 1)
                        .unwrap_or_else(|| "?".to_owned())
                })
                .collect();
            return Some(format!("Func<{}>", types.join(",")));
        }
        let (head, arguments) = parts(written);
        if arguments.is_empty()
            && let Some((_, value)) = variables.iter().find(|(name, _)| *name == head)
        {
            return known(value).map(|value| value + &arrays);
        }
        if !head
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '#'))
        {
            return None;
        }
        let imports = self.file_imports.get(file as usize);
        let class = match head.strip_prefix('#') {
            Some(_) => head.to_owned(),
            None => match self.resolve_type(file, imports, scope, head) {
                Some((types, _)) => {
                    let wanted = arguments.len();
                    let mut fitting = types.iter().filter(|&&class| {
                        let record = &self.symbols[class as usize];
                        types.len() == 1
                            || super::overloads::csharp_variables(&record.signature, &record.name)
                                .len()
                                == wanted
                    });
                    let class = *fitting.next()?;
                    // Parts of one class stand in several files.
                    let name = |class: u32| &self.symbols[class as usize].name;
                    if fitting.any(|&other| name(other) != name(class)) {
                        return None;
                    }
                    format!("#{class}")
                }
                None if dart && matches!(head, "Future" | "FutureOr") => {
                    dart_flow::AWAITED.to_owned()
                }
                None => simple(head).to_owned(),
            },
        };
        let arguments: Vec<String> = arguments
            .into_iter()
            .map(|argument| {
                self.flow_type((file, scope), argument, variables, depth + 1)
                    .unwrap_or_else(|| "?".to_owned())
            })
            .collect();
        // `typedef Handler<T> = Future<T> Function(Request)` of Dart
        if dart
            && let Some(alias) = class_of(&class)
            && let Some((_, meant)) = self.symbols[alias as usize]
                .signature
                .strip_prefix("typedef ")
                .and_then(|signature| signature.split_once('='))
        {
            let record = &self.symbols[alias as usize];
            let place = (record.file, None);
            let value = format!("{class}<{}>", arguments.join(","));
            let variables = self.flow_bound(alias, &value);
            let meant = meant.trim().trim_end_matches(';');
            return self.flow_type(place, meant, &variables, depth + 1);
        }
        // `typealias Handler = (Row) -> Unit` of Kotlin and Swift
        if (kotlin || self.is_swift(file))
            && let Some(alias) = class_of(&class)
            && let record = &self.symbols[alias as usize]
            && record.kind == SymKind::Alias
            && let Some((_, meant)) = record.signature.split_once('=')
        {
            let value = format!("{class}<{}>", arguments.join(","));
            let variables = self.flow_bound(alias, &value);
            return self.flow_type((record.file, None), meant, &variables, depth + 1);
        }
        if arguments.is_empty() {
            return Some(class + &arrays);
        }
        Some(format!("{class}<{}>{arrays}", arguments.join(",")))
    }

    /// The classes above a value of the project with their arguments, itself first; types of the
    /// platform among them too.
    pub(super) fn flow_above(&self, value: &str) -> Rc<[String]> {
        if let Some(known) = FLOW.with_borrow(|flow| flow.above.get(value).cloned()) {
            return known;
        }
        let found: Rc<[String]> = self.follow_above(value).into();
        FLOW.with_borrow_mut(|flow| flow.above.insert(value.to_owned(), Rc::clone(&found)));
        found
    }

    fn follow_above(&self, value: &str) -> Vec<String> {
        let mut found = vec![value.to_owned()];
        let mut at = 0;
        while at < found.len() && found.len() < MOST {
            let value = found[at].clone();
            at += 1;
            let Some(class) = class_of(&value) else {
                continue;
            };
            let record = &self.symbols[class as usize];
            let variables = self.flow_bound(class, &value);
            let place = (record.file, Some(class - self.base[record.file as usize]));
            let parts = self.dotnet_parts.get(&class);
            let parts = parts.map_or(std::slice::from_ref(&class), |parts| parts);
            let stated = parts.iter().flat_map(|&part| {
                let part = &self.symbols[part as usize];
                stated_above(&part.signature, &part.name)
            });
            for written in stated {
                if let Some(above) = self.flow_type(place, written, &variables, 0)
                    && !found.contains(&above)
                    && class_of(&above) != Some(class)
                {
                    found.push(above);
                }
            }
        }
        found
    }

    /// The type parameters of a class with the arguments of a value of it.
    fn flow_bound(&self, class: u32, value: &str) -> Variables<'_> {
        let variables = self.flow_variables(class);
        if variables.is_empty() {
            return Vec::new();
        }
        let (_, arguments) = parts(value);
        let same = arguments.len() == variables.len();
        variables
            .into_iter()
            .enumerate()
            .map(|(at, name)| {
                let argument = arguments.get(at).filter(|_| same).copied().unwrap_or("?");
                (name, argument.to_owned())
            })
            .collect()
    }

    /// The methods or the field `name` of a value, and the value of the class that has them.
    pub(super) fn flow_members(&self, value: &str, name: &str) -> Option<(String, Ids)> {
        let value = dart_flow::awaited(value, name);
        self.flow_above(value).iter().find_map(|above| {
            let class = class_of(above)?;
            let file = self.symbols[class as usize].file;
            // An extension of Dart adds its methods to the class.
            let mut members = if self.file_type(file) == Some(FileType::Dart) {
                self.members(class, name)
            } else {
                self.members_direct(class, name)
            };
            members.retain(|&mut member| self.symbols[member as usize].kind.is_callable());
            let field = self.field_types.contains_key(&(class, name));
            (field || !members.is_empty()).then(|| (above.clone(), members))
        })
    }

    /// What a field of a value holds.
    fn flow_field(&self, value: &str, name: &str) -> Option<String> {
        let value = dart_flow::awaited(value, name);
        // `Outer.this` and `Row.class` of Java
        if name == "this" {
            return Some(value.to_owned());
        }
        if name == "class" {
            return Some(format!("Class<{value}>"));
        }
        if value.starts_with('(')
            && let Some(found) = swift_flow::tuple_part(value, name)
        {
            return Some(found);
        }
        if value.starts_with('(') {
            let part = name.strip_prefix("Item")?.parse::<usize>().ok()?;
            return tuple_part(value, part.checked_sub(1)?);
        }
        for above in &*self.flow_above(value) {
            let Some(class) = class_of(above) else {
                if let Some(found) = platform_member(above, name, false) {
                    return Some(found);
                }
                continue;
            };
            let record = &self.symbols[class as usize];
            let place = (record.file, Some(class - self.base[record.file as usize]));
            let variables = self.flow_bound(class, above);
            if let Some(written) = self.written_field(class, name) {
                if let Some(value) = written.strip_prefix('@') {
                    return self.flow_held(class, value);
                }
                return self.flow_type(place, written, &variables, 0);
            }
            if let Some(written) = self.field_types.get(&(class, name)) {
                // `final log = Log.root;` of Dart
                if let Some(path) = written.strip_prefix(facts::TYPEOF_PREFIX) {
                    let around = format!("{}:{}:{path}", facts::NO_BYTE, record.line);
                    return self.flow_held(class, &around);
                }
                let written = written
                    .strip_prefix(facts::FULL_TYPE_PREFIX)
                    .unwrap_or(written);
                return self.flow_type(place, written, &variables, 0);
            }
            if record.kind == SymKind::Enum {
                if !self.members_direct(class, name).is_empty() {
                    return Some(above.clone());
                }
                if name == "entries" && self.is_kotlin(record.file) {
                    return Some(format!("List<{above}>"));
                }
            }
        }
        None
    }

    /// The value that a property or function of Kotlin without a type is given.
    fn flow_held(&self, holder: u32, value: &str) -> Option<String> {
        let _guard = super::DepthGuard::enter()?;
        let record = &self.symbols[holder as usize];
        let scope = Some(holder - self.base[record.file as usize]);
        let around = super::receiver_call("", scope, record.line, facts::NO_BYTE);
        let imports = self.file_imports.get(record.file as usize)?;
        self.flow_placed(record.file, imports, &around, value)
    }

    /// What a method gives that was called on `receiver`, `forms` being the arguments.
    fn flow_result(
        &self,
        place: (u32, &Imports, &Ref),
        method: u32,
        receiver: Option<&str>,
        forms: &str,
    ) -> Option<String> {
        let record = &self.symbols[method as usize];
        if record.kind.is_type() {
            return Some(format!("#{method}"));
        }
        // The constructor of a class has its name.
        if record.parent != NONE && self.symbols[record.parent as usize].name == record.name {
            return Some(format!("#{}", record.parent));
        }
        let header = self.header(method);
        if self.is_kotlin(record.file) {
            let Some(written) = kotlin_flow::result(header, &record.name) else {
                let value = self.written_field(method, facts::LAMBDA_RESULT)?;
                return self.flow_held(method, value.strip_prefix('@')?);
            };
            let variables = self.flow_called(place, method, receiver, forms);
            let home = (record.file, Some(method - self.base[record.file as usize]));
            return self.flow_type(home, written, &variables, 0);
        }
        if self.is_swift(record.file) {
            if *record.name == *"init" {
                return (record.parent != NONE).then(|| format!("#{}", record.parent));
            }
            let written = super::swift_types::result_text(header, &record.name)?;
            if written.trim_end_matches(['?', '!']) == "Self" {
                return receiver
                    .map(str::to_owned)
                    .or_else(|| (record.parent != NONE).then(|| format!("#{}", record.parent)));
            }
            let variables = self.flow_called(place, method, receiver, forms);
            let home = (record.file, Some(method - self.base[record.file as usize]));
            return self.flow_type(home, written, &variables, 0);
        }
        // `factory Row.first(..)` and `Row.first(..)` of Dart give a row.
        if record.parent != NONE
            && self.file_type(record.file) == Some(FileType::Dart)
            && dart_flow::constructs(header, &self.symbols[record.parent as usize].name)
        {
            let own = format!("#{}", record.parent);
            return Some(
                receiver
                    .filter(|value| value.starts_with(&own))
                    .map_or(own, str::to_owned),
            );
        }
        // `Row get first` of Dart
        let getter = header.strip_suffix(record.name.as_str());
        let getter = getter.and_then(|before| before.trim_end().strip_suffix(" get"));
        let before = before_name(header, &record.name).trim_end_matches('.');
        let written = last(getter.unwrap_or(before))?;
        if written == "void" {
            return None;
        }
        let variables = self.flow_called(place, method, receiver, forms);
        let home = (record.file, Some(method - self.base[record.file as usize]));
        self.flow_type(home, written, &variables, 0)
    }

    /// What the type parameters around a method and its own stand for in a call.
    fn flow_called(
        &self,
        place: (u32, &Imports, &Ref),
        method: u32,
        receiver: Option<&str>,
        forms: &str,
    ) -> Variables<'_> {
        let record = &self.symbols[method as usize];
        let mut variables = match (record.parent, receiver) {
            (NONE, _) => Vec::new(),
            (class, Some(receiver)) => {
                let above = self.flow_above(receiver);
                let of = |wanted: &dyn Fn(u32) -> bool| {
                    let mut above = above.iter();
                    above.find(|value| class_of(value).is_some_and(wanted))
                };
                // `Opt.Builder extends Arg.Builder<Builder>`: the very class before one with its
                // name, which another part of a C# class has.
                let named =
                    |id: u32| self.symbols[id as usize].name == self.symbols[class as usize].name;
                let holder = of(&|id| id == class).or_else(|| of(&named));
                self.flow_bound(class, holder.map_or("", String::as_str))
            }
            (class, None) => self.flow_bound(class, ""),
        };
        let own = self.flow_variables(method);
        if own.is_empty() {
            return variables;
        }
        let header = self.header(method);
        let mut parameters =
            super::overloads::parameter_list(header, &record.name, self.names_first(record.file))
                .unwrap_or_default();
        let mut found: Variables<'_> = Vec::new();
        // `fun <T> T.tap(run: (T) -> Unit): T`
        if self.is_kotlin(record.file)
            && let Some(receiver) = receiver
            && let Some(first) = kotlin_flow::receiver(header, &record.name)
        {
            self.flow_unify(record.file, first, receiver, &own, &mut found);
        }
        let extension = parameters
            .first()
            .is_some_and(|first| first.starts_with("this "));
        if extension {
            let first = parameters.remove(0);
            if let Some(receiver) = receiver {
                let first = super::overloads::written_type(first, self.names_first(record.file));
                let first = first.strip_prefix("this ").unwrap_or(first);
                self.flow_unify(record.file, first, receiver, &own, &mut found);
            }
        }
        let (asked, forms) = match forms.strip_prefix(ASKED) {
            Some(forms) => (true, forms),
            None => (false, forms),
        };
        let (types, forms) = super::overloads::stated_types(forms).unwrap_or(("", forms));
        // `Get<Row>()`
        let stated: Vec<&str> = types.split(' ').skip(1).collect();
        let (file, imports, reference) = place;
        if self.is_swift(record.file) {
            self.swift_called(place, method, forms, asked, &own, &mut found);
        } else if stated.len() == own.len() {
            for (name, written) in own.iter().zip(&stated) {
                let value = self.flow_type((file, reference.scope), written, &Vec::new(), 0);
                found.push((name, value.unwrap_or_else(|| "?".to_owned())));
            }
        } else {
            let forms = forms.split(',').filter(|form| !form.is_empty());
            for (at, (parameter, form)) in parameters.iter().zip(forms).enumerate() {
                let written =
                    super::overloads::written_type(parameter, self.names_first(record.file));
                if !own.iter().any(|name| written.contains(name)) {
                    continue;
                }
                if form.starts_with("->") {
                    // `R` of `Function<T, R>` is what the lambda gives.
                    let (head, types) = parts(written.trim_end_matches('?'));
                    let result = types.last().filter(|_| gives_its_last(head));
                    if let Some(result) = result.filter(|_| !asked)
                        && let Some(value) = self.argument_gives(place, at)
                    {
                        self.flow_unify(record.file, result, &value, &own, &mut found);
                    }
                    continue;
                }
                if let Some(value) = self.flow_form(file, imports, reference, form) {
                    self.flow_unify(record.file, written, &value, &own, &mut found);
                }
            }
        }
        for name in own {
            let value = found.iter().find(|(known, _)| *known == name);
            let value = value.map(|(_, value)| value.clone());
            let value = value.filter(|value| value != "?").or_else(|| {
                // `B` of `test<B extends Bloc>` is one at least.
                let dart = self.file_type(record.file) == Some(FileType::Dart);
                let bound = dart.then(|| dart_flow::bound(header, &record.name, name))??;
                let home = Some(method - self.base[record.file as usize]);
                self.flow_type((record.file, home), bound, &Vec::new(), 0)
            });
            let value = value.unwrap_or_else(|| "?".to_owned());
            // A type parameter of the method hides one of the class.
            variables.retain(|(known, _)| *known != name);
            variables.push((name, value));
        }
        variables
    }

    /// What the arguments of a call of Swift say about the type parameters of its function.
    fn swift_called<'t>(
        &self,
        place: (u32, &Imports, &Ref),
        method: u32,
        forms: &str,
        asked: bool,
        own: &[&'t str],
        found: &mut Variables<'t>,
    ) {
        let record = &self.symbols[method as usize];
        let (file, imports, reference) = place;
        let Some(parameters) =
            super::swift_overloads::parameters(self.header(method), &record.name, false)
        else {
            return;
        };
        let forms = forms.split(',').filter_map(|form| form.split_once(':'));
        let mut next = 0;
        for (label, form) in forms {
            let taken = match label {
                "#" => parameters
                    .iter()
                    .rposition(|parameter| parameter.written.contains("->")),
                _ => (next..parameters.len()).find(|&at| parameters[at].label == label),
            };
            let Some(at) = taken else { return };
            next = at + 1;
            let Some(written) = swift_flow::plain(parameters[at].written) else {
                continue;
            };
            if !own.iter().any(|name| written.contains(name)) {
                continue;
            }
            let value = if form == "->" {
                let (_, types) = parts(&written);
                let given = || self.lambda_given(file, imports, reference, &reference.name);
                if let (false, Some(result)) = (asked, types.last())
                    && let Some(value) = given()
                {
                    self.flow_unify(record.file, result, &value, own, found);
                }
                continue;
            } else {
                self.flow_form(file, imports, reference, form)
            };
            if let Some(value) = value {
                self.flow_unify(record.file, &written, &value, own, found);
            }
        }
    }

    /// Finds what the type parameters `own` stand for where a parameter `written` takes `value`.
    pub(super) fn flow_unify<'t>(
        &self,
        file: u32,
        written: &str,
        value: &str,
        own: &[&'t str],
        found: &mut Variables<'t>,
    ) {
        let written = without_annotations(written)
            .trim_end_matches('?')
            .trim_end_matches("...");
        let written = written
            .strip_prefix("? extends ")
            .or_else(|| written.strip_prefix("? super "))
            .map_or(written, without_annotations);
        if let Some(name) = own.iter().find(|name| **name == written) {
            if value != "?" && !found.iter().any(|(known, _)| known == name) {
                found.push((name, value.to_owned()));
            }
            return;
        }
        if let (Some(written), Some(value)) = (written.strip_suffix("[]"), value.strip_suffix("[]"))
        {
            return self.flow_unify(file, written, value, own, found);
        }
        let (head, wanted) = parts(written);
        if wanted.is_empty() {
            return;
        }
        let class = self.flow_type((file, None), head, &Vec::new(), 0);
        for above in &*self.flow_above(value) {
            let (given, arguments) = parts(above);
            let same = class.as_deref() == Some(given)
                || is_list(simple(head)) && is_list(given) && wanted.len() == 1;
            if same && arguments.len() == wanted.len() {
                for (wanted, given) in wanted.iter().zip(arguments) {
                    self.flow_unify(file, wanted, given, own, found);
                }
                return;
            }
        }
    }

    /// The value of an argument by its form (`SourceIdentityKind::CallArguments`).
    fn flow_form(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        form: &str,
    ) -> Option<String> {
        let form = form.rsplit(':').next().unwrap_or(form);
        if let Some(written) = form.strip_prefix('=') {
            if written.starts_with(['#', '?']) {
                return None;
            }
            return self.flow_type((file, reference.scope), written, &Vec::new(), 0);
        }
        self.flow_steps(
            file,
            imports,
            reference,
            form.strip_prefix('@')?,
            Place::Argument,
        )
    }

    /// The value of `store.rows[].name()`.
    pub(super) fn flow_path(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &str,
    ) -> Option<String> {
        self.flow_steps(file, imports, reference, path, Place::Receiver)
    }

    /// The value of a path in front of a call, or of an `argument` of it.
    pub(super) fn flow_steps(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &str,
        place_of_path: Place,
    ) -> Option<String> {
        let _guard = super::DepthGuard::enter()?;
        // The arguments of a call in the path stand behind it.
        let follows = matches!(
            self.file_type(file),
            Some(FileType::Java | FileType::CSharp | FileType::Swift)
        );
        // The call in front of the next one; nothing once one was not found.
        let chain = std::cell::Cell::new(Some(None));
        let called = |name: &str| {
            let byte = if place_of_path == Place::Argument {
                self.inner_call(file, reference.byte, name)
            } else {
                let before = chain.get().filter(|_| follows);
                let found = before.and_then(|before| {
                    Self::called_in(place_of_path, reference.byte, before, name)
                });
                chain.set(found.map(Some));
                found
            };
            byte.map(|byte| Ref {
                byte,
                ..reference.clone()
            })
        };
        let forms = |call: &Option<Ref>| {
            call.as_ref()
                .map_or("", |call| self.flow_forms(file, call.byte))
        };
        // `new Rows<String>() {}` of Java
        if let Some(made) = path.strip_prefix("new ")
            && let Some(open) = made.find('(')
            && let Some(close) = super::chains::closing(made.as_bytes(), open, b'(', b')')
            && let Some(body) = made[close + 1..].trim_start().strip_prefix('{')
            && body.ends_with('}')
        {
            return self.flow_type((file, reference.scope), &made[..open], &Vec::new(), 0);
        }
        let expressed = matches!(
            self.file_type(file),
            Some(FileType::Java | FileType::CSharp | FileType::Dart | FileType::Kotlin)
        ) && flow_expression::is_one(path);
        if expressed
            && let Some(value) =
                self.flow_expression((file, imports, reference), path, place_of_path)
        {
            return Some(value);
        }
        if path.starts_with("from ")
            && let Some(value) = self.flow_query((file, imports, reference), path, place_of_path)
        {
            return Some(value);
        }
        // `(await store.Load()).Page` of C#
        if let Some(waits) = path.strip_prefix("(await ")
            && let Some(close) = super::chains::closing(path.as_bytes(), 0, b'(', b')')
        {
            let inner = &waits[..close - "(await ".len()];
            let mut value =
                waited(self.flow_steps(file, imports, reference, inner, place_of_path)?)?;
            for name in path[close + 1..].split('.').filter(|name| !name.is_empty()) {
                value = match name.strip_suffix("()") {
                    Some(name) => self.flow_call((file, imports, reference), &value, name, "")?,
                    None => self.flow_field(&value, name)?,
                };
            }
            return Some(value);
        }
        // `(pet as Fox).dog` of Kotlin
        if self.is_kotlin(file)
            && let Some((written, rest)) = kotlin_flow::cast(path)
        {
            let mut value = self.flow_type((file, reference.scope), written, &Vec::new(), 0)?;
            for name in rest.split('.').filter(|name| !name.is_empty()) {
                value = self.flow_field(&value, name.trim_end_matches(['?', '!']))?;
            }
            return Some(value);
        }
        let swift = if self.is_swift(file) {
            Some(swift_flow::path(path)?)
        } else {
            None
        };
        if let Some(swift_flow::Path::Cast(written, rest)) = &swift {
            let mut value = self.flow_type((file, reference.scope), written, &Vec::new(), 0)?;
            for name in rest.split('.').filter(|name| !name.is_empty()) {
                value = match name.split_once('(') {
                    Some((name, _)) => {
                        self.flow_call((file, imports, reference), &value, name, "")?
                    }
                    None => self.flow_field(&value, name)?,
                };
            }
            return Some(value);
        }
        let text = if let Some(swift_flow::Path::Steps(plain)) = swift {
            Cow::Owned(plain.replace("[]", "[0]"))
        } else if self.is_kotlin(file) && path.contains('{') {
            Cow::Owned(kotlin_flow::without_lambdas(path)?.replace("[]", "[0]"))
        } else if path.contains("[]") {
            Cow::Owned(path.replace("[]", "[0]"))
        } else {
            Cow::Borrowed(path)
        };
        let steps = super::chains::indexed_steps(&text)?;
        let (head, rest) = steps.split_first()?;
        let place = (file, imports, reference);
        let mut value = if head.name == "this" || head.name == "self" && self.is_swift(file) {
            self.flow_own(file, reference.scope)?
        } else if head.call {
            // `parse(input)` calls what a name of C# holds.
            let held = self
                .binding(
                    file,
                    reference.scope,
                    head.name,
                    reference.line,
                    reference.byte,
                )
                .and_then(|binding| self.flow_binding(place, binding))
                .and_then(|value| {
                    // `row()` calls the `invoke` of a class of Kotlin.
                    let made = class_of(&value).is_some();
                    if made && self.is_kotlin(file) {
                        return self.flow_call(place, &value, "invoke", "");
                    }
                    // `check(1)` calls the `call` of a class of Dart.
                    if made && self.file_type(file) == Some(FileType::Dart) {
                        return self
                            .flow_invoked(&value)
                            .or_else(|| self.flow_call(place, &value, "call", ""));
                    }
                    self.flow_invoked(&value)
                });
            match held {
                Some(value) => value,
                None => {
                    let call = called(head.name);
                    let place = (file, imports, call.as_ref().unwrap_or(reference));
                    // Overloads can differ by the arguments and agree without them.
                    self.flow_bare(place, head.name, forms(&call))
                        .or_else(|| self.flow_kept(place, head.name, forms(&call)))
                        .or_else(|| self.flow_bare(place, head.name, ""))
                        .or_else(|| {
                            // `maker()` of a field that holds a function
                            let own = self.enclosing_type_chain(file, reference.scope)?;
                            own.iter().find_map(|&class| {
                                let held = self.flow_field(&self.flow_itself(class), head.name)?;
                                self.flow_invoked(&held).or_else(|| {
                                    // An object of Dart is called by its `call`.
                                    let dart = self.file_type(file) == Some(FileType::Dart);
                                    dart.then(|| self.flow_call(place, &held, "call", ""))?
                                })
                            })
                        })?
                }
            }
        } else if let Some(binding) = self.binding(
            file,
            reference.scope,
            head.name,
            reference.line,
            reference.byte,
        ) && let Some(value) = {
            let value = self.flow_binding(place, binding);
            // The value of a property of Kotlin is kept with its class; a name of a function hides
            // the property.
            let property = self.is_kotlin(file)
                && binding.scope.is_some_and(|scope| {
                    let holder = &self.symbols[(self.base[file as usize] + scope) as usize];
                    holder.kind.is_type()
                });
            if value.is_none() && !property {
                return None;
            }
            value
        } {
            value
        } else {
            let own = self
                .enclosing_type_chain(file, reference.scope)
                .unwrap_or_default();
            // `with(store) { rows.first() }`: the receiver of the lambda comes first.
            let receiver = self
                .kotlin_receiver_binding(file, reference.scope, reference.line, reference.byte)
                .and_then(|binding| {
                    match self.kotlin_receiver_type(file, imports, reference, binding) {
                        Receiver::Known(types, _) if types.len() == 1 => {
                            Some(self.flow_itself(types[0]))
                        }
                        _ => None,
                    }
                });
            let field = receiver
                .and_then(|receiver| self.flow_field(&receiver, head.name))
                .or_else(|| {
                    own.iter().find_map(|class| {
                        let own = self.flow_itself(*class);
                        self.flow_field(&own, head.name)
                    })
                });
            match field {
                Some(value) => value,
                None if self.file_type(file) == Some(FileType::Dart)
                    && let Some(value) = self
                        .flow_global(place, head.name)
                        .or_else(|| self.flow_bare(place, head.name, "")) =>
                {
                    value
                }
                None => self
                    .flow_type((file, reference.scope), head.name, &Vec::new(), 0)
                    .filter(|_| head.name.starts_with(char::is_uppercase))?,
            }
        };
        for step in rest {
            value = self.flow_step(place, value, step, &called)?;
        }
        Some(value)
    }

    /// The value one step behind another one; `called` finds the call of a name in the path.
    fn flow_step(
        &self,
        place: (u32, &Imports, &Ref),
        value: String,
        step: &super::chains::Step<'_>,
        called: &dyn Fn(&str) -> Option<Ref>,
    ) -> Option<String> {
        let (file, imports, reference) = place;
        // `((Square)shape).#part0.page`
        if let Some(part) = step.name.strip_prefix(facts::STEP_PART) {
            return self.flow_part(&value, part.parse().ok()?);
        }
        if step.name == facts::STEP_ITEM {
            return self
                .flow_above(&value)
                .iter()
                .find_map(|above| element(above));
        }
        let forms = |call: &Option<Ref>| {
            call.as_ref()
                .map_or("", |call| self.flow_forms(file, call.byte))
        };
        if step.name == facts::STEP_INDEX {
            let (head, arguments) = parts(&value);
            return match arguments.as_slice() {
                [_, item] if head.ends_with("Lookup") => Some(format!("IEnumerable<{item}>")),
                [_, item] if head.ends_with("Dictionary") || head.ends_with("Map") => known(item),
                [one, ..] if self.is_swift(file) && class_of(&value).is_none() => known(one),
                // `store[1]` of a type with a `subscript`
                _ if self.is_swift(file) && class_of(&value).is_some() => {
                    self.flow_call(place, &value, "subscript", "")
                }
                // `store[1]` of a class with `operator fun get`
                _ if self.is_kotlin(file) && class_of(&value).is_some() => {
                    self.flow_call(place, &value, "get", "")
                }
                _ => element(&value),
            };
        }
        if step.call {
            let call = called(step.name);
            let place = (file, imports, call.as_ref().unwrap_or(reference));
            // The arguments chose one of several overloads before.
            let chosen = call
                .as_ref()
                .filter(|_| self.file_type(file) == Some(FileType::CSharp));
            let chosen = chosen.and_then(|call| {
                FLOW.with_borrow(
                    |flow| match flow.calls.get(&call.byte)?.targets.as_slice() {
                        &[target] => Some(target),
                        _ => None,
                    },
                )
            });
            if let Some(chosen) = chosen
                && let Some(result) = self.flow_result(place, chosen, Some(&value), forms(&call))
            {
                return Some(result);
            }
            return self
                .flow_call(place, &value, step.name, forms(&call))
                .or_else(|| self.flow_kept(place, step.name, forms(&call)))
                .or_else(|| self.flow_call(place, &value, step.name, ""))
                .or_else(|| {
                    // `row.check(1)` of a field of Dart that holds a function or an object
                    let dart = self.file_type(file) == Some(FileType::Dart);
                    let held = dart.then(|| self.flow_field(&value, step.name))??;
                    self.flow_invoked(&held)
                        .or_else(|| self.flow_call(place, &held, "call", ""))
                });
        }
        // A getter of Dart is read like a field.
        self.flow_field(&value, step.name).or_else(|| {
            // `cats.first` and `result.count` of Swift are written without brackets.
            if self.is_swift(file) || self.file_type(file) == Some(FileType::Dart) {
                return self.flow_call(place, &value, step.name, "");
            }
            // `point.Value` of a `Point?`
            let nullable = self.file_type(file) == Some(FileType::CSharp) && step.name == "Value";
            nullable.then_some(value)
        })
    }

    /// The steps behind a value that a text in brackets gave: `(open ? row : other).page.open()`.
    pub(super) fn flow_rest(
        &self,
        place: (u32, &Imports, &Ref),
        value: String,
        steps: &[super::chains::Step<'_>],
        stands: Place,
    ) -> Option<String> {
        let (file, _, reference) = place;
        let called = |name: &str| {
            let byte = if stands == Place::Argument {
                self.inner_call(file, reference.byte, name)
            } else {
                Self::called_in(stands, reference.byte, None, name)
            };
            byte.map(|byte| Ref {
                byte,
                ..reference.clone()
            })
        };
        steps.iter().try_fold(value, |value, step| {
            self.flow_step(place, value, step, &called)
        })
    }

    /// What a check of the platform or of Guava gives back: its first argument.
    fn flow_kept(&self, place: (u32, &Imports, &Ref), name: &str, forms: &str) -> Option<String> {
        const CHECKS: [&str; 5] = [
            "requireNonNull",
            "requireNonNullElse",
            "checkNotNull",
            "verifyNotNull",
            "requireNotNull",
        ];
        let (file, imports, reference) = place;
        CHECKS
            .contains(&name)
            .then(|| self.flow_form(file, imports, reference, forms.split(',').next()?))?
    }

    /// A class as a value of itself: `Box<T>` inside of `class Box<T>`.
    fn flow_itself(&self, class: u32) -> String {
        format!("#{class}")
    }

    fn flow_own(&self, file: u32, scope: Option<u32>) -> Option<String> {
        let own = self.enclosing_type_chain(file, scope)?;
        own.first().map(|&class| self.flow_itself(class))
    }

    /// What `load()` gives, a method of the class around it or of one of its own above.
    fn flow_bare(&self, place: (u32, &Imports, &Ref), name: &str, forms: &str) -> Option<String> {
        let (file, imports, reference) = place;
        // `Row()` behind `new`
        if name.starts_with(char::is_uppercase)
            && let Some(value) = self.flow_type((file, reference.scope), name, &Vec::new(), 0)
            && class_of(&value).is_some()
        {
            return Some(value);
        }
        let own = self
            .enclosing_type_chain(file, reference.scope)
            .unwrap_or_default();
        // `getProvider(..)` in `new Module() { .. }`
        let bodies = self.body_classes(file, reference.byte).into_iter();
        let bodies = bodies
            .filter_map(|class| self.flow_type((file, reference.scope), class, &Vec::new(), 0));
        let own = own.iter().map(|&class| self.flow_itself(class));
        let found = bodies
            .chain(own)
            .find_map(|own| self.flow_members(&own, name));
        if let Some((holder, methods)) = found {
            // `maker()` calls what a property of Kotlin holds.
            if methods.is_empty() && self.is_kotlin(file) {
                return self.flow_invoked(&self.flow_field(&holder, name)?);
            }
            return self.flow_shared(place, &methods, Some(&holder), forms);
        }
        match imports.names.get(name) {
            Some(Target::Symbols(methods)) => self.flow_shared(place, methods, None, forms),
            // A function of the library or of an imported one.
            _ if self.file_type(file) == Some(FileType::Dart)
                || self.is_kotlin(file)
                || self.is_swift(file) =>
            {
                let (line, byte) = (reference.line, reference.byte);
                let call = super::receiver_call(name, reference.scope, line, byte);
                let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
                    return self.kotlin_made(place, name, forms);
                };
                let functions: Vec<u32> = targets.iter().map(|&(target, _)| target).collect();
                self.flow_shared(place, &functions, None, forms)
            }
            _ => None,
        }
    }

    /// What a function of the library of Kotlin gives: `with(cat) { it.dog }`, `listOf(cat)`.
    fn kotlin_made(&self, place: (u32, &Imports, &Ref), name: &str, forms: &str) -> Option<String> {
        let (file, imports, reference) = place;
        if !self.is_kotlin(file) {
            return None;
        }
        if kotlin_flow::follows_lambda(name) {
            let given = self.lambda_given(file, imports, reference, name)?;
            return match name {
                "lazy" => Some(format!("Lazy<{given}>")),
                "async" => Some(format!("Deferred<{given}>")),
                "buildList" => None,
                "runCatching" => Some(format!("Result<{given}>")),
                _ => Some(given),
            };
        }
        let list = kotlin_flow::made_list(name)?;
        let forms = match forms {
            "" => self.flow_forms(file, Self::called_near(reference, name)?),
            forms => forms,
        };
        let mut values = forms
            .split(',')
            .map(|form| self.flow_form(file, imports, reference, form));
        let first = values.next()??;
        if list == "Pair" {
            return Some(format!(
                "Pair<{first},{}>",
                values.next()?.as_deref().unwrap_or("?")
            ));
        }
        Some(format!("{list}<{first}>"))
    }

    /// What a variable outside of the classes of Dart holds: `const codec = Codec._();`.
    fn flow_global(&self, place: (u32, &Imports, &Ref), name: &str) -> Option<String> {
        let (file, imports, reference) = place;
        let read = Ref {
            kind: facts::RefKind::Value,
            name: name.into(),
            qualifier: None,
            ..reference.clone()
        };
        let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &read) else {
            return None;
        };
        let [(found, _)] = targets.as_slice() else {
            return None;
        };
        let record = self.symbols.get(*found as usize)?;
        if !matches!(record.kind, SymKind::Const | SymKind::Var) || record.parent != NONE {
            return None;
        }
        let (declared, value) = match record.signature.split_once('=') {
            Some((declared, value)) => (declared, value.trim()),
            None => (record.signature.as_str(), ""),
        };
        let declared = declared.trim().strip_suffix(name)?.trim_end();
        if let Some(written) = last(declared)
            && !matches!(written, "const" | "final" | "var" | "late")
        {
            return self.flow_type((record.file, None), written, &Vec::new(), 0);
        }
        let around = Ref {
            scope: None,
            line: record.line,
            byte: facts::NO_BYTE,
            ..read
        };
        let imports = self.file_imports.get(record.file as usize)?;
        self.flow_path(record.file, imports, &around, value)
    }

    /// The result that all methods of a name share.
    fn flow_shared(
        &self,
        place: (u32, &Imports, &Ref),
        methods: &[u32],
        receiver: Option<&str>,
        forms: &str,
    ) -> Option<String> {
        let mut results = methods
            .iter()
            .map(|&method| self.flow_result(place, method, receiver, forms));
        let first = results.next()??;
        results
            .all(|result| result.as_deref() == Some(first.as_str()))
            .then_some(first)
    }

    /// `Row` for a value of `E` in `class Rows<E extends Row>`.
    fn dart_bound(&self, (file, scope): (u32, Option<u32>), value: &str) -> Option<String> {
        if !value.starts_with(char::is_uppercase) || value.contains(['<', '[', '(']) {
            return None;
        }
        let facts = self.facts(file)?;
        super::scope_chain(facts, scope).find_map(|local| {
            let symbol = self.base[file as usize] + local;
            let record = &self.symbols[symbol as usize];
            let bound = dart_flow::bound(self.header(symbol), &record.name, value)?;
            self.flow_type((file, Some(local)), bound, &Vec::new(), 0)
        })
    }

    /// What a delegate of C# gives: `Func<int, Row>`, `delegate Row Parse(Text text)`.
    fn flow_invoked(&self, value: &str) -> Option<String> {
        let (head, arguments) = parts(value);
        if head == "Func" {
            return known(arguments.last()?);
        }
        let class = class_of(value)?;
        let record = &self.symbols[class as usize];
        let header = self.header(class);
        let before = before_name(header, &record.name);
        if !before.split_whitespace().any(|word| word == "delegate") {
            return None;
        }
        let home = (record.file, Some(class - self.base[record.file as usize]));
        self.flow_type(home, last(before)?, &self.flow_bound(class, value), 0)
    }

    /// What a method of a value gives.
    pub(super) fn flow_call(
        &self,
        place: (u32, &Imports, &Ref),
        value: &str,
        name: &str,
        forms: &str,
    ) -> Option<String> {
        let value = dart_flow::awaited(value, name);
        if let Some((_, methods)) = self.flow_members(value, name)
            && !methods.is_empty()
        {
            // `Map<Row>(cell)` is no `Map<A, B>(A cell)`.
            let stated = super::overloads::stated_types(forms)
                .map_or(0, |(types, _)| types.split(' ').skip(1).count());
            let fits = |method: &&u32| self.flow_variables(**method).len() == stated;
            let fitting: Ids = methods.iter().filter(fits).copied().collect();
            let methods = if stated == 0 || fitting.is_empty() {
                methods
            } else {
                fitting
            };
            return self.flow_shared(place, &methods, Some(value), forms);
        }
        if name == "getClass" {
            return Some(format!("Class<{value}>"));
        }
        // `count.GetValueOrDefault()` of an `int?`, whose mark is not kept.
        if name == "GetValueOrDefault" && !head(value).ends_with("Dictionary") {
            return Some(value.to_owned());
        }
        let (file, imports, reference) = place;
        if let Some(class) = class_of(value)
            && self.symbols[class as usize].kind == SymKind::Enum
            && matches!(
                self.file_type(file),
                Some(FileType::Kotlin | FileType::Java)
            )
        {
            match name {
                "valueOf" => return Some(value.to_owned()),
                "values" if self.is_kotlin(file) => return Some(format!("Array<{value}>")),
                "values" => return Some(format!("{value}[]")),
                _ => {}
            }
        }
        if self.is_kotlin(file) {
            if name == "copy" && class_of(value).is_some() {
                return Some(value.to_owned());
            }
            if let Some(part) = name.strip_prefix("component") {
                return self.flow_part(value, part.parse::<usize>().ok()?.checked_sub(1)?);
            }
            let given = kotlin_flow::follows_lambda(name)
                .then(|| self.lambda_given(file, imports, reference, name))
                .flatten();
            let found = self
                .flow_above(value)
                .iter()
                .find_map(|above| kotlin_flow::member(above, name, given.as_deref()));
            if found.is_some() {
                return found;
            }
        }
        if self.is_swift(file) {
            // `decoder.decode(Row.self, from: data)`
            if name == "decode"
                && let Some(form) = forms.split(',').next()
                && let Some(class) = form
                    .strip_prefix("_:@")
                    .and_then(|form| form.strip_suffix(".self"))
            {
                return self.flow_type((file, reference.scope), class, &Vec::new(), 0);
            }
            let given = swift_flow::follows_closure(name)
                .then(|| self.lambda_given(file, imports, reference, name))
                .flatten();
            let found = self
                .flow_above(value)
                .iter()
                .find_map(|above| swift_flow::member(above, name, given.as_deref()));
            if found.is_some() {
                return found;
            }
        }
        // `row.id()` of `record Row(int id)`
        if let Some(class) = class_of(value) {
            let record = &self.symbols[class as usize];
            let head = before_name(&record.signature, &record.name);
            if self.file_type(record.file) == Some(FileType::Java)
                && head.split_whitespace().any(|word| word == "record")
            {
                return self.flow_field(value, name);
            }
        }
        let held = (name == "Invoke").then(|| value.to_owned());
        let held = held.or_else(|| self.flow_field(value, name));
        if let Some(result) = held.and_then(|held| self.flow_invoked(&held)) {
            return Some(result);
        }
        self.flow_above(value)
            .iter()
            .filter(|above| class_of(above).is_none())
            .find_map(|above| platform_member(above, name, true))
            .or_else(|| {
                let follows = matches!(
                    self.file_type(file),
                    Some(FileType::Java | FileType::CSharp)
                );
                let above = follows.then(|| self.flow_above(value))?;
                let mut above = above.iter().filter(|above| class_of(above).is_none());
                above.find_map(|above| self.flow_given(place, above, name, forms))
            })
            .or_else(|| {
                let (types, _) = super::overloads::stated_types(forms)?;
                let (_, stated) = types.split_once(' ')?;
                let (file, _, reference) = place;
                let one = self.flow_type((file, reference.scope), stated, &Vec::new(), 0)?;
                match name {
                    "OfType" | "Cast" => Some(format!("IEnumerable<{one}>")),
                    _ if crate::domain::dotnet_text::gives_its_type(name) => {
                        Some(if name.ends_with("Services") {
                            format!("IEnumerable<{one}>")
                        } else {
                            one
                        })
                    }
                    _ => None,
                }
            })
    }

    /// The value of a local name.
    fn flow_binding(&self, place: (u32, &Imports, &Ref), binding: &Binding) -> Option<String> {
        let (file, imports, reference) = place;
        // What the reader of a type by its name in the file cannot know: `@typeof:rows.#item`.
        let followed = self
            .is_swift(file)
            .then(|| self.written_local(file, binding))
            .flatten()
            .and_then(|kept| kept.strip_prefix('@').map(str::to_owned));
        let binding = &match followed {
            Some(path) => Binding {
                type_name: path.into(),
                name: Name::default(),
                declared: false,
                ..binding.clone()
            },
            None => binding.clone(),
        };
        let written = binding.type_name.as_str();
        if let Some(chain) = written.strip_prefix(facts::CHAIN_QUALIFIER_PREFIX) {
            // `s,Get(),Add,#arg0x1`: the second parameter of the lambda that `Add` takes first.
            let (callee, places) = chain.rsplit_once(",#arg")?;
            let (argument, parameter) = places.rsplit_once('x')?;
            // `cats.forEach { (name, cat) -> .. }`
            if let Some((parameter, part)) = parameter.split_once('/') {
                let whole = Binding {
                    type_name: format!(
                        "{}{callee},{}{argument}x{parameter}",
                        facts::CHAIN_QUALIFIER_PREFIX,
                        facts::STEP_CLOSURE_PARAMETER
                    )
                    .into(),
                    ..binding.clone()
                };
                let value = self.flow_binding(place, &whole)?;
                return self.flow_part(&value, part.parse().ok()?);
            }
            // `(Handler<Row>) row -> ..`
            if let Some(stated) = callee.strip_prefix('=') {
                let before = Ref {
                    line: binding.line,
                    byte: binding.value_byte,
                    ..reference.clone()
                };
                let function = match stated.strip_prefix('@') {
                    // `options.Loaded += (row, count) => ..`
                    Some(path) => self.flow_path(file, imports, &before, path)?,
                    None => self.flow_type((file, binding.scope), stated, &Vec::new(), 0)?,
                };
                return self.flow_function(&function, parameter.parse().ok()?);
            }
            let callee = callee.rsplit(',').next()?.trim_end_matches("()");
            let call = FLOW.with_borrow(|flow| {
                let before = flow.calls.range(..binding.value_byte).rev().take(FAR);
                let mut named = before.filter(|(_, call)| *call.reference.name == *callee);
                named.next().map(|(byte, _)| *byte)
            })?;
            return self.flow_lambda(place, call, argument, parameter.parse().ok()?);
        }
        let before = Ref {
            line: binding.line,
            byte: binding.value_byte,
            ..reference.clone()
        };
        if binding.declared {
            let kept = self.written_local(file, binding);
            let written = kept.as_deref().unwrap_or(written);
            let written = written
                .strip_prefix(facts::FULL_TYPE_PREFIX)
                .unwrap_or(written);
            return self.flow_type((file, binding.scope), written, &Vec::new(), 0);
        }
        // `var rows = new List<Row>()`
        if let Some(kept) = self.written_local(file, binding) {
            return self.flow_type((file, binding.scope), &kept, &Vec::new(), 0);
        }
        if let Some(path) = written.strip_prefix(facts::TYPEOF_PREFIX) {
            return self.flow_item((file, imports, &before), path);
        }
        if written.contains(':') {
            return None;
        }
        if written.contains(['(', '.']) {
            return self.flow_steps(file, imports, &before, written, Place::Value);
        }
        self.flow_type((file, binding.scope), written, &Vec::new(), 0)
    }

    /// The value of a path that can end with an item or a part: `rows.#item.#part1`.
    fn flow_item(&self, place: (u32, &Imports, &Ref), path: &str) -> Option<String> {
        let (file, imports, reference) = place;
        let Some((whole, step)) = path
            .rsplit_once('.')
            .filter(|(_, step)| step.starts_with('#'))
        else {
            return self.flow_steps(file, imports, reference, path, Place::Value);
        };
        let value = self.flow_item(place, whole)?;
        // `case .dog(let dog, _)` of a pet
        if let Some((name, part)) = step
            .strip_prefix(facts::STEP_CASE)
            .and_then(|case| case.split_once(':'))
        {
            return self.swift_payload(&value, name, part.parse().ok()?);
        }
        if step == facts::STEP_AWAIT {
            return waited(value);
        }
        if step == facts::STEP_SHIFT {
            let class = class_of(&value)?;
            return (self.symbols[class as usize].kind == SymKind::Enum).then_some(value);
        }
        match step.strip_prefix(facts::STEP_PART) {
            Some(part) => self.flow_part(&value, part.parse().ok()?),
            None if self.is_swift(file) => self
                .flow_above(&value)
                .iter()
                .find_map(|above| swift_flow::element(above)),
            None => self
                .flow_above(&value)
                .iter()
                .find_map(|above| element(above)),
        }
    }

    /// What a case of an enum of Swift holds: `Dog` of `case dog(Dog, name: String)`.
    fn swift_payload(&self, value: &str, name: &str, part: usize) -> Option<String> {
        let (head, arguments) = parts(value);
        match (head, arguments.as_slice(), name) {
            ("Result", [one, ..], "success") => return known(one),
            ("Result", [_, failure], "failure") => return known(failure),
            (_, _, "some") => return known(value),
            _ => {}
        }
        let class = class_of(value)?;
        let case = *self.members_direct(class, name).first()?;
        let record = &self.symbols[case as usize];
        let written = swift_flow::payload(self.header(case), &record.name, part)?;
        let home = (
            record.file,
            Some(class - self.base[self.symbols[class as usize].file as usize]),
        );
        self.flow_type(home, &written, &self.flow_bound(class, value), 0)
    }

    /// What `val (first, second) = value` takes out.
    fn flow_part(&self, value: &str, part: usize) -> Option<String> {
        let Some(class) = class_of(value) else {
            return tuple_part(value, part);
        };
        let record = &self.symbols[class as usize];
        // The properties of a data class in the order of its constructor, the parts of a record.
        let first = self.is_kotlin(record.file);
        if !first && !before_name(self.header(class), &record.name).contains("record") {
            return None;
        }
        let list = super::overloads::parameter_list(self.header(class), &record.name, first)?;
        let written = super::overloads::written_type(list.get(part)?, first);
        let home = (record.file, Some(class - self.base[record.file as usize]));
        self.flow_type(home, written, &self.flow_bound(class, value), 0)
    }

    /// The parameter `place` of the lambda that the call at `byte` takes as its argument.
    fn flow_lambda(
        &self,
        around: (u32, &Imports, &Ref),
        byte: u32,
        argument: &str,
        place: usize,
    ) -> Option<String> {
        let _guard = super::DepthGuard::enter()?;
        let call = FLOW.with_borrow(|flow| flow.calls.get(&byte).cloned())?;
        let (file, imports, _) = around;
        // `Add(new() { Done = row => .. })` of C#
        let (argument, member) = match argument.split_once('.') {
            Some((argument, member)) => (argument, Some(member)),
            None => (argument, None),
        };
        let receiver = self.call_receiver(file, imports, byte);
        let &[target] = call.targets.as_slice() else {
            if !call.targets.is_empty() {
                return None;
            }
            let name = call.reference.name;
            if let Some(value) = hosting_lambda(name.as_str(), place) {
                return Some(value.to_owned());
            }
            // `rows.sort(Comparator.comparing(row -> row.id()))`
            if matches!(
                name.as_str(),
                "comparing" | "comparingInt" | "comparingLong" | "comparingDouble"
            ) {
                let sorts = FLOW.with_borrow(|flow| {
                    let (_, before) = flow.calls.range(..byte).next_back()?;
                    let sorts = matches!(
                        before.reference.name.as_str(),
                        "sort" | "sorted" | "max" | "min"
                    );
                    sorts.then_some(before.reference.byte)
                })?;
                let rows = self.call_receiver(file, imports, sorts)?;
                return self
                    .flow_above(&rows)
                    .iter()
                    .find_map(|above| element(above));
            }
            let receiver = receiver?;
            if self.is_kotlin(file) {
                return self
                    .flow_above(&receiver)
                    .iter()
                    .find_map(|above| kotlin_flow::lambda(above, name.as_str(), place));
            }
            if self.is_swift(file) {
                return self
                    .flow_above(&receiver)
                    .iter()
                    .find_map(|above| swift_flow::closure(above, name.as_str(), place));
            }
            return self
                .flow_above(&receiver)
                .iter()
                .find_map(|above| platform_lambda(above, name.as_str(), place));
        };
        let record = &self.symbols[target as usize];
        let callables = if record.kind.is_type() {
            // `new Row(cell => cell.go())` runs a constructor.
            let constructor = if self.is_swift(record.file) {
                "init"
            } else {
                record.name.as_str()
            };
            let mut made = self.members_direct(target, constructor);
            // Dart has one constructor of a name, whose parameters can be named.
            if !matches!(
                self.file_type(record.file),
                Some(FileType::Dart | FileType::Swift)
            ) {
                made.retain(|&mut made| self.takes_count(made, call.reference.arity));
            }
            made
        } else {
            Ids::from_slice(&[target])
        };
        // What the lambda gives is not asked for what it takes.
        let forms = format!("{ASKED}{}", self.flow_forms(file, byte));
        let mut found = callables.iter().filter_map(|&callable| {
            let record = &self.symbols[callable as usize];
            let header = self.header(callable);
            let swift = self
                .is_swift(record.file)
                .then(|| super::swift_overloads::parameters(header, &record.name, false))
                .flatten();
            let written = if let Some(list) = &swift {
                let function = |at: &usize| list[*at].written.contains("->");
                let taken = match argument {
                    "last" | "*" => (0..list.len()).rev().find(function),
                    _ => match argument.parse::<usize>() {
                        Ok(at) => Some(at).filter(|at| *at < list.len()),
                        Err(_) => (0..list.len()).find(|&at| list[at].label == argument),
                    },
                };
                list[taken?].written
            } else if self.file_type(record.file) == Some(FileType::Dart) {
                let list = dart_flow::parameters(header, &record.name)?;
                let taken = match argument.strip_prefix('@') {
                    Some(name) => list.into_iter().find(|it| it.named && it.name == name),
                    None => {
                        let mut placed = list.into_iter().filter(|it| !it.named);
                        placed.nth(argument.parse().ok()?)
                    }
                }?;
                if taken.written.is_empty() {
                    // `this.onTap` has the type of the field.
                    let own = format!("#{}", record.parent);
                    return self.flow_function(&self.flow_field(&own, taken.name)?, place);
                }
                taken.written
            } else {
                let list = super::overloads::parameter_list(
                    header,
                    &record.name,
                    self.names_first(record.file),
                )?;
                let extension = list.first().is_some_and(|first| first.starts_with("this "));
                let shift = usize::from(extension && receiver.is_some());
                // The lambda behind the brackets is the last parameter.
                let argument = match argument {
                    "*" => list.len().checked_sub(1 + shift)?,
                    _ => argument.parse::<usize>().ok()?,
                };
                let last = list.last().filter(|last| last.starts_with("params "));
                let taken = list.get(argument + shift).or(last)?;
                let written = super::overloads::written_type(taken, self.names_first(record.file));
                // `params Action<Row>[] actions` takes any number of them.
                match written.strip_prefix("params ") {
                    Some(list) => list
                        .trim_end_matches('?')
                        .strip_suffix("[]")
                        .unwrap_or(list),
                    None => written,
                }
            };
            let variables = self.flow_called(around, callable, receiver.as_deref(), &forms);
            let home = (
                record.file,
                Some(callable - self.base[record.file as usize]),
            );
            let mut function = self.flow_type(home, written, &variables, 0)?;
            if let Some(member) = member {
                function = self.flow_field(&function, member)?;
            }
            self.flow_function(&function, place)
        });
        let first = found.next()?;
        found.all(|other| other == first).then_some(first)
    }

    /// The parameter `place` of a function that a value takes.
    fn flow_function(&self, function: &str, place: usize) -> Option<String> {
        let Some(class) = class_of(function) else {
            return function_parameter(function, place);
        };
        let record = &self.symbols[class as usize];
        let variables = self.flow_bound(class, function);
        let home = (record.file, Some(class - self.base[record.file as usize]));
        let header = self.header(class);
        if header.split_whitespace().any(|word| word == "delegate") {
            let list = super::overloads::parameter_list(
                header,
                &record.name,
                self.names_first(record.file),
            )?;
            let written =
                super::overloads::written_type(list.get(place)?, self.names_first(record.file));
            return self.flow_type(home, written, &variables, 0);
        }
        // The one method without a body that an interface has or takes over.
        for above in &*self.flow_above(function) {
            let Some(class) = class_of(above) else {
                if let Some(found) = function_parameter(above, place) {
                    return Some(found);
                }
                continue;
            };
            let record = &self.symbols[class as usize];
            if record.kind != SymKind::Iface {
                return None;
            }
            let end = self.base.get(record.file as usize + 1).copied();
            let end = end.unwrap_or(self.symbols.len() as u32);
            let mut open = (class + 1..end)
                .take_while(|&member| self.symbols[member as usize].file == record.file)
                .filter(|&member| {
                    let member = &self.symbols[member as usize];
                    let head = before_name(&member.signature, &member.name);
                    member.parent == class
                        && member.kind.is_callable()
                        && !head
                            .split_whitespace()
                            .any(|word| matches!(word, "default" | "static" | "private"))
                });
            let Some(method) = open.next() else { continue };
            if open.next().is_some() {
                return None;
            }
            let record = &self.symbols[method as usize];
            let list = super::overloads::parameter_list(
                self.header(method),
                &record.name,
                self.names_first(record.file),
            )?;
            let written =
                super::overloads::written_type(list.get(place)?, self.names_first(record.file));
            let variables = self.flow_bound(class, above);
            let home = (record.file, Some(method - self.base[record.file as usize]));
            return self.flow_type(home, written, &variables, 0);
        }
        None
    }

    /// The receiver of a call: the result of the call before it, else what its text gives.
    pub(super) fn flow_receiver(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        before: Option<u32>,
    ) -> Option<String> {
        if let Some(value) = before.and_then(|before| self.call_value(file, imports, before)) {
            let limit = self.flow_limit((file, reference.scope), &value, &reference.name);
            return Some(limit.unwrap_or(value));
        }
        match reference.qualifier.as_deref() {
            Some("super") | None => None,
            Some(path) => {
                let value = self.flow_path(file, imports, reference, path)?;
                let limit = self.flow_limit((file, reference.scope), &value, &reference.name);
                Some(limit.unwrap_or(value))
            }
        }
    }

    /// The bound of a type parameter of Java that has the method: `Named` for `getName` on a value
    /// of `T extends Row & Named`. The nearest declaration of `T` counts.
    fn flow_limit(
        &self,
        (file, scope): (u32, Option<u32>),
        value: &str,
        name: &str,
    ) -> Option<String> {
        let kotlin = self.is_kotlin(file);
        if self.file_type(file) == Some(FileType::Dart) {
            return self.dart_bound((file, scope), value);
        }
        if self.file_type(file) == Some(FileType::CSharp) && !value.contains(['#', '<', '[']) {
            return self.flow_where((file, scope), value, name);
        }
        if !kotlin && self.file_type(file) != Some(FileType::Java)
            || value.contains(['#', '<', '['])
        {
            return None;
        }
        let facts = self.facts(file)?;
        let mut current = scope;
        while let Some(local) = current {
            let symbol = self.base[file as usize] + local;
            if self.flow_variables(symbol).contains(&value) {
                let header = self.header(symbol);
                if kotlin {
                    let named = &self.symbols[symbol as usize].name;
                    let bound = kotlin_flow::bound(header, named, value)?;
                    let bound = self.flow_type((file, scope), bound, &Vec::new(), 0)?;
                    return self.flow_members(&bound, name).is_some().then_some(bound);
                }
                let start = if self.symbols[symbol as usize].kind.is_callable() {
                    0
                } else {
                    let class = self.symbols[symbol as usize].name.as_str();
                    header.find(class)? + class.len()
                };
                let open = start + header[start..].find('<')?;
                let close = super::chains::closing(header.as_bytes(), open, b'<', b'>')?;
                let bounds = list(&header[open + 1..close])
                    .into_iter()
                    .find_map(|part| part.trim().strip_prefix(value)?.strip_prefix(" extends "))?;
                return bounds.split('&').find_map(|bound| {
                    let bound = self.flow_type((file, scope), bound, &Vec::new(), 0)?;
                    self.flow_members(&bound, name).is_some().then_some(bound)
                });
            }
            current = facts.symbols.get(local as usize)?.parent;
        }
        None
    }

    /// The methods of a receiver that a call can mean.
    pub(super) fn flow_targets(&self, reference: &Ref, receiver: &str) -> Option<Outcome> {
        let (_, mut methods) = self.flow_members(receiver, &reference.name)?;
        // Dart has one method of a name, whose parameters can be named.
        methods.retain(|&mut method| {
            let file = self.symbols[method as usize].file;
            self.file_type(file) == Some(FileType::Dart)
                || self.takes_count(method, reference.arity)
        });
        (!methods.is_empty()).then(|| {
            let targets = methods
                .iter()
                .map(|&method| (method, Confidence::Inferred))
                .collect();
            Outcome::Targets(targets, Confidence::Inferred)
        })
    }

    /// The extension methods of an answer that take the receiver: `services.AddStore()` is not the
    /// `AddStore` of a logger.
    pub(super) fn flow_extension(&self, receiver: &str, outcome: &Outcome) -> Option<Outcome> {
        let Outcome::Targets(targets, confidence) = outcome else {
            return None;
        };
        let above = self.flow_above(receiver);
        let taking = |&&(method, _): &&(u32, Confidence)| {
            let symbol = &self.symbols[method as usize];
            super::dotnet::extended_type(&symbol.signature).is_some_and(|extended| {
                above.iter().any(|value| {
                    let head = head(value);
                    let class = head
                        .strip_prefix('#')
                        .and_then(|it| it.parse::<usize>().ok());
                    let name = class.map_or(head, |class| self.symbols[class].name.as_str());
                    // `ServiceCollection` is an `IServiceCollection`.
                    extended == name || extended.strip_prefix('I') == Some(name)
                })
            })
        };
        let mut kept: super::Targets = targets.iter().filter(taking).copied().collect();
        let mut confidence = *confidence;
        if kept.is_empty() || kept.len() == targets.len() {
            return None;
        }
        if let [(only, sure)] = kept.as_mut_slice()
            && !self.instance_method_named(&self.symbols[*only as usize].name)
        {
            (*sure, confidence) = (Confidence::Exact, Confidence::Exact);
        }
        Some(Outcome::Targets(kept, confidence))
    }

    /// Whether an argument of C# names a method without calling it: `Each(rows.Add)`.
    pub(super) fn flow_names_method(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &str,
    ) -> bool {
        let Some((receiver, name)) = path.rsplit_once('.').filter(|_| !path.ends_with(')')) else {
            return false;
        };
        self.flow_path(file, imports, reference, receiver)
            .is_some_and(|value| {
                let head = head(&value);
                self.flow_members(&value, name).is_some()
                    || is_list(head) && matches!(name, "Add" | "Contains" | "Enqueue" | "Remove")
            })
    }

    /// The name and class of an argument that no other rule tells.
    pub(super) fn flow_argument(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &str,
    ) -> Option<(&'static str, u32)> {
        let value = self.flow_steps(file, imports, reference, path, Place::Argument)?;
        let arrays = &value[value.trim_end_matches("[]").len()..];
        let head = head(&value[..value.len() - arrays.len()]);
        let (name, class) = match head.strip_prefix('#') {
            Some(class) => {
                let class = class.parse::<u32>().ok()?;
                (self.symbols[class as usize].name.as_str(), class)
            }
            None => (head, NONE),
        };
        if name == "?" {
            return None;
        }
        // The type arguments of a function tell overloads apart.
        if arrays.is_empty() && matches!(name, "Action" | "Func" | "Predicate") {
            return Some((Name::new(&value).as_str(), NONE));
        }
        if arrays.is_empty() {
            return Some((Name::new(name).as_str(), class));
        }
        let name = format!("{name}{arrays}");
        Some((Name::new(&name).as_str(), NONE))
    }
}

/// The types that a class of Java or C# states above itself, with their arguments.
fn stated_above<'t>(signature: &'t str, name: &str) -> Vec<&'t str> {
    let Some((at, _)) = crate::domain::places::places(signature, name).find(|&(at, _)| {
        let word = |ch: char| ch.is_alphanumeric() || ch == '_';
        !signature[..at].ends_with(word) && !signature[at + name.len()..].starts_with(word)
    }) else {
        return Vec::new();
    };
    let mut rest = signature[at + name.len()..].trim_start();
    if rest.starts_with('<') {
        let Some(close) = super::chains::closing(rest.as_bytes(), 0, b'<', b'>') else {
            return Vec::new();
        };
        rest = rest[close + 1..].trim_start();
    }
    // `record Row(int a) : Base`
    if rest.starts_with('(') {
        let Some(close) = super::chains::closing(rest.as_bytes(), 0, b'(', b')') else {
            return Vec::new();
        };
        rest = rest[close + 1..].trim_start();
    }
    let rest = rest.split(" where ").next().unwrap_or(rest);
    let rest = rest.split(" permits ").next().unwrap_or(rest);
    let mut found = Vec::new();
    let above = match rest.strip_prefix(':') {
        Some(above) => vec![above],
        None => {
            let (extends, implements) = match rest.split_once("implements ") {
                Some((extends, implements)) => (extends, implements),
                None => (rest, ""),
            };
            vec![
                extends.trim().strip_prefix("extends ").unwrap_or(""),
                implements,
            ]
        }
    };
    for part in above.into_iter().flat_map(list) {
        // `Base(1)` of a C# record
        let part = part.split('(').next().unwrap_or(part).trim();
        if !part.is_empty() {
            found.push(part);
        }
    }
    found
}

/// `Row` of `@Nullable Row`.
fn without_annotations(written: &str) -> &str {
    let mut written = written.trim();
    while written.starts_with('@') {
        let Some(end) = written.find(|ch: char| ch.is_whitespace() || ch == '(') else {
            break;
        };
        let close = if written[end..].starts_with('(') {
            match super::chains::closing(written.as_bytes(), end, b'(', b')') {
                Some(close) => close + 1,
                None => break,
            }
        } else {
            end
        };
        written = written[close..].trim_start();
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_types_above_a_class_keep_their_arguments() {
        for (signature, expected) in [
            (
                "public class Row<K, V extends X<K>> extends Base<K> implements A<V>, B",
                vec!["Base<K>", "A<V>", "B"],
            ),
            (
                "interface Row<T> extends A<T>, B<T, C<T>>",
                vec!["A<T>", "B<T, C<T>>"],
            ),
            (
                "public sealed class Row<T> : Base<T>, IRow where T : class",
                vec!["Base<T>", "IRow"],
            ),
            ("record Row(int A) : Base(A), IRow", vec!["Base", "IRow"]),
            ("class Row", vec![]),
            ("class Row<T", vec![]),
        ] {
            assert_eq!(stated_above(signature, "Row"), expected, "{signature}");
        }
    }

    #[test]
    fn members_of_the_platform_give_their_arguments() {
        for (value, name, expected) in [
            ("Map<String,#7>", "get", Some("#7")),
            (
                "HashMap<String,#7>",
                "entrySet",
                Some("Set<Entry<String,#7>>"),
            ),
            ("List<#7<#9>>", "get", Some("#7<#9>")),
            ("List<#7>", "stream", Some("Stream<#7>")),
            ("Stream<#7>", "map", None),
            ("#7[]", "Where", Some("#7[]")),
            ("Dictionary<String,#7>", "Values", Some("ICollection<#7>")),
            (
                "Dictionary<String,#7>",
                "First",
                Some("KeyValuePair<String,#7>"),
            ),
            ("List<?>", "get", None),
            ("Row", "get", None),
        ] {
            assert_eq!(
                platform_member(value, name, true).as_deref(),
                expected,
                "{value}.{name}"
            );
        }
        assert_eq!(
            platform_lambda("Map<String,#7>", "forEach", 1).as_deref(),
            Some("#7")
        );
        assert_eq!(
            platform_lambda("Stream<#7>", "map", 0).as_deref(),
            Some("#7")
        );
        assert_eq!(platform_lambda("Stream<#7>", "map", 1), None);
        assert_eq!(
            function_parameter("Func<#7,#8,#9>", 1).as_deref(),
            Some("#8")
        );
        assert_eq!(function_parameter("Func<#7,#8,#9>", 2), None);
        assert_eq!(
            function_parameter("BiConsumer<#7,#8>", 1).as_deref(),
            Some("#8")
        );
    }
}
