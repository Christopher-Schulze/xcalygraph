//! Types of Rust values behind standard containers: `Option<Store>`, `&[Store]`, the items of an
//! iterator and the parameters of a closure. A value keeps its written type with the arguments
//! until a step reaches a declared type of the project.

use super::Ids;
use super::chains::{ChainFailure, Step};
use super::*;

/// What the steps so far prove about a value.
#[derive(Clone)]
pub(super) enum RustValue {
    /// Declared types of the project.
    Project(Ids),
    /// A generic type of the project whose `impl` blocks differ by argument, and the name of its
    /// argument: `Builder<Ready>`.
    Applied { types: Ids, argument: String },
    /// Type as written in `file`, read from `scope`; `Self` there is the type `this`.
    Written {
        text: String,
        file: u32,
        scope: Option<u32>,
        this: Option<Ids>,
    },
    /// A standard value whose arguments no source states, such as the result of `map`.
    Standard,
    /// A value of a generic type of another crate (`Response<Body>`) and its only project
    /// argument; `reached` behind a call or field, which can only lead there or out of the root.
    Foreign { argument: Ids, reached: bool },
}

/// The expression whose value is read: its file, scope and place.
#[derive(Clone, Copy)]
pub(super) struct Site {
    file: u32,
    scope: Option<u32>,
    line: u32,
    byte: u32,
}

impl Site {
    pub(super) fn of(file: u32, reference: &Ref) -> Self {
        Self {
            file,
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
        }
    }
}

/// Binding of a file by index, and the scope that reads it.
type BindingUse = (u32, usize, Option<u32>);

thread_local! {
    /// Values of the variables of the file in work: every use of a variable needs the same one.
    static KNOWN_VALUES: std::cell::RefCell<HashMap<BindingUse, Result<RustValue, ChainFailure>>> =
        std::cell::RefCell::new(HashMap::default());
}

/// Forgets the values of the previous file.
pub(super) fn start_file() {
    KNOWN_VALUES.with_borrow_mut(HashMap::clear);
}

/// Marks resolved types inside a written one: `Option<#12>`.
const KNOWN_TYPES: char = '#';

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Container {
    Wrapper,
    Sequence,
    Set,
    Map,
    Iterator,
    Tuple,
    /// A lock: its value lies behind a guard.
    Lock,
    /// What `lock()` gives: a guard, inside a `Result` or not, depending on the crate.
    Guard,
    Weak,
    /// A cell that is filled once.
    Once,
    /// The receiving end of a channel or thread.
    Received,
}

/// Splits `text` at commas outside any bracket.
fn arguments(text: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0i32;
    let mut previous = ' ';
    text.split(move |ch: char| {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' if previous == '-' => {}
            '>' | ')' | ']' => depth -= 1,
            _ => {}
        }
        previous = ch;
        ch == ',' && depth == 0
    })
    .map(str::trim)
    .filter(|part| !part.is_empty() && !part.starts_with('\''))
}

/// The type behind references, lifetimes, `dyn`, `impl` and owning pointers.
pub(super) fn pointee(text: &str) -> &str {
    let mut rest = text.trim();
    loop {
        let before = rest;
        rest = rest.trim_start_matches(['&', '*', ' ']);
        if rest.starts_with('\'') {
            rest = rest.split_once(' ').map_or("", |(_, tail)| tail);
        }
        if let Some(tail) = match rest.as_bytes().first() {
            Some(b'm') => rest.strip_prefix("mut "),
            Some(b'c') => rest.strip_prefix("const "),
            Some(b'd') => rest.strip_prefix("dyn "),
            Some(b'i') => rest.strip_prefix("impl "),
            _ => None,
        } {
            rest = tail;
            continue;
        }
        if let Some((head, inner)) = rest.strip_suffix('>').and_then(|text| text.split_once('<'))
            && matches!(
                rust::path_name(head),
                "Box"
                    | "Arc"
                    | "Rc"
                    | "Pin"
                    | "Cow"
                    | "NonNull"
                    | "LazyLock"
                    | "LazyCell"
                    | "ManuallyDrop"
            )
            && let Some(first) = arguments(inner).next()
        {
            rest = first;
        }
        if rest == before {
            return rest;
        }
    }
}

/// Container kind and arguments of a type that names one.
pub(super) fn container(text: &str) -> Option<(Container, Vec<&str>)> {
    let text = pointee(text);
    if let Some(inner) = text.strip_prefix('(') {
        let parts: Vec<&str> = arguments(inner.strip_suffix(')')?).collect();
        return (parts.len() > 1).then_some((Container::Tuple, parts));
    }
    if let Some(inner) = text.strip_prefix('[') {
        let inner = inner.strip_suffix(']')?;
        let element = match inner.rsplit_once(';') {
            Some((element, length)) if !length.contains([')', ']', '>']) => element,
            _ => inner,
        };
        return Some((Container::Sequence, vec![element.trim()]));
    }
    let (head, inner) = text.split_once('<')?;
    // `Iterator<Item = T> + 'a` ends at its own bracket.
    let close = {
        let mut depth = 1i32;
        let mut previous = ' ';
        inner.char_indices().find_map(|(at, ch)| {
            match ch {
                '<' => depth += 1,
                '>' if previous != '-' => depth -= 1,
                _ => {}
            }
            previous = ch;
            (depth == 0).then_some(at)
        })?
    };
    let mut parts: Vec<&str> = arguments(&inner[..close]).collect();
    let kind = match rust::path_name(head.trim()) {
        "Option" | "Result" => Container::Wrapper,
        "Vec" | "VecDeque" | "BinaryHeap" | "LinkedList" => Container::Sequence,
        "SmallVec" => {
            let (_, array) = container(parts.first()?)?;
            return Some((Container::Sequence, array));
        }
        "Mutex" | "RwLock" => Container::Lock,
        "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard" => Container::Guard,
        "Weak" => Container::Weak,
        "OnceCell" | "OnceLock" => Container::Once,
        "Receiver" | "JoinHandle" => Container::Received,
        "HashSet" | "BTreeSet" | "FxHashSet" | "IndexSet" => Container::Set,
        "HashMap" | "BTreeMap" | "FxHashMap" | "IndexMap" => Container::Map,
        "Iterator" | "IntoIterator" | "DoubleEndedIterator" | "ExactSizeIterator" => {
            for part in &mut parts {
                *part = part.strip_prefix("Item")?.trim().strip_prefix('=')?.trim();
            }
            Container::Iterator
        }
        _ => return None,
    };
    (!parts.is_empty()).then_some((kind, parts))
}

/// The value type of a written `Result<T, E>` or `Option<T>`.
pub(super) fn wrapped(text: &str) -> Option<&str> {
    container(text)
        .filter(|(kind, _)| *kind == Container::Wrapper)
        .map(|(_, parts)| parts[0])
}

/// Whether a receiver is written as a tuple.
pub(super) fn is_tuple(text: &str) -> bool {
    text.starts_with('(') && matches!(container(text), Some((Container::Tuple, _)))
}

/// Type that a call of `method` on the container gives, `None` when its arguments are lost.
pub(super) fn method_result(kind: Container, parts: &[&str], method: &str) -> Option<String> {
    let first = *parts.first()?;
    let option = |inner: &str| Some(format!("Option<{inner}>"));
    let iterator = |item: &str| Some(format!("Iterator<Item = {item}>"));
    match kind {
        Container::Wrapper => match method {
            "unwrap" | "expect" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default"
            | "unwrap_unchecked" | "get_or_insert" | "get_or_insert_with" | "insert"
            | "flatten" => Some(first.to_owned()),
            "ok" | "replace" => option(first),
            "ok_or" | "ok_or_else" => Some(format!("Result<{first}>")),
            "err" => option(parts.get(1)?),
            "unwrap_err" | "expect_err" => Some((*parts.get(1)?).to_owned()),
            "iter" | "iter_mut" | "into_iter" => iterator(first),
            // An error conversion keeps the value and loses the error.
            "context" | "with_context" | "map_err" | "or_else" => Some(format!("Result<{first}>")),
            "as_deref" | "as_deref_mut" | "as_mut" | "as_ref" | "clone" | "cloned" | "copied"
            | "filter" | "inspect" | "inspect_err" | "or" | "take" | "take_if" | "xor" => {
                Some(format!("Result<{}>", parts.join(", ")))
            }
            _ => None,
        },
        Container::Sequence | Container::Set => match method {
            "iter"
            | "iter_mut"
            | "into_iter"
            | "drain"
            | "extract_if"
            | "par_iter"
            | "par_iter_mut"
            | "into_par_iter"
            | "union"
            | "intersection"
            | "difference"
            | "symmetric_difference"
            | "range" => iterator(first),
            "get" | "first" | "last" | "pop" | "pop_first" | "pop_last" | "take" | "get_mut"
            | "first_mut" | "last_mut" | "pop_front" | "pop_back" | "front" | "back"
            | "front_mut" | "back_mut" | "peek" => option(first),
            "remove" | "swap_remove" | "get_unchecked" | "get_unchecked_mut"
                if kind == Container::Sequence =>
            {
                Some(first.to_owned())
            }
            "split_first" | "split_last" => option(&format!("({first}, [{first}])")),
            "chunks" | "chunks_exact" | "windows" | "split" => iterator(&format!("[{first}]")),
            "split_at" => Some(format!("([{first}], [{first}])")),
            "clone" | "as_slice" | "as_mut_slice" | "as_ref" | "as_mut" | "to_vec" | "to_owned"
            | "into_boxed_slice" | "into_vec" | "split_off" => Some(format!("[{first}]")),
            _ => None,
        },
        Container::Map => {
            let value = *parts.get(1)?;
            match method {
                "get" | "get_mut" | "remove" | "insert" => option(value),
                "values" | "values_mut" | "into_values" => iterator(value),
                "keys" | "into_keys" => iterator(first),
                "iter" | "iter_mut" | "iter_mut2" | "into_iter" | "drain" | "range"
                | "par_iter" => iterator(&format!("({first}, {value})")),
                "get_key_value" | "first_key_value" | "last_key_value" | "pop_first"
                | "pop_last" | "remove_entry" | "get_index" | "get_index_mut" | "first"
                | "first_mut" | "last" | "last_mut" | "pop" => {
                    option(&format!("({first}, {value})"))
                }
                "clone" | "as_ref" | "as_mut" | "to_owned" => {
                    Some(format!("HashMap<{first}, {value}>"))
                }
                _ => None,
            }
        }
        Container::Iterator => match method {
            "next" | "next_back" | "last" | "nth" | "max" | "min" | "max_by" | "min_by"
            | "max_by_key" | "min_by_key" | "find" | "rfind" | "reduce" | "peek" | "next_if" => {
                option(first)
            }
            "filter" | "skip" | "take" | "rev" | "chain" | "peekable" | "cloned" | "copied"
            | "by_ref" | "skip_while" | "take_while" | "step_by" | "fuse" | "inspect"
            | "into_iter" | "iter" => iterator(first),
            "enumerate" => iterator(&format!("(usize, {first})")),
            "flatten" => iterator(&item(first)?),
            _ => None,
        },
        Container::Lock => match method {
            "lock" | "read" | "write" | "try_lock" | "try_read" | "try_write" | "get_mut"
            | "into_inner" => Some(format!("MutexGuard<{first}>")),
            "clone" => Some(format!("Mutex<{first}>")),
            _ => None,
        },
        Container::Guard => match method {
            "unwrap" | "expect" | "unwrap_or_else" => Some(first.to_owned()),
            "ok" => option(first),
            _ => None,
        },
        Container::Weak => match method {
            "upgrade" => option(first),
            "clone" => Some(format!("Weak<{first}>")),
            _ => None,
        },
        Container::Once => match method {
            "get" | "get_mut" | "take" | "into_inner" => option(first),
            "get_or_init" => Some(first.to_owned()),
            "get_or_try_init" => Some(format!("Result<{first}>")),
            _ => None,
        },
        Container::Received => match method {
            "recv" | "try_recv" | "recv_timeout" | "blocking_recv" | "join" => {
                Some(format!("Result<{first}>"))
            }
            "iter" | "try_iter" | "into_iter" => iterator(first),
            _ => None,
        },
        Container::Tuple => match method {
            "clone" | "to_owned" => Some(format!("({})", parts.join(", "))),
            _ => None,
        },
    }
}

/// Item type of a loop over `text`.
pub(super) fn item(text: &str) -> Option<String> {
    let (kind, parts) = container(text)?;
    match kind {
        Container::Map => Some(format!("({}, {})", parts.first()?, parts.get(1)?)),
        Container::Tuple | Container::Lock | Container::Weak | Container::Once => None,
        _ => Some((*parts.first()?).to_owned()),
    }
}

/// Type of parameter `index` of the closure given to `method`.
pub(super) fn closure_parameter(
    kind: Container,
    parts: &[&str],
    method: &str,
    argument: usize,
    index: usize,
) -> Option<String> {
    let first = *parts.first()?;
    // The fallback of Result::map_or_else receives E. Option's fallback takes no argument.
    if kind == Container::Wrapper && method == "map_or_else" && argument == 0 && index == 0 {
        return Some((*parts.get(1)?).to_owned());
    }
    let callback = match method {
        "map_or"
        | "map_or_else"
        | "fold"
        | "try_fold"
        | "scan"
        | "binary_search_by_key"
        | "select_nth_unstable_by_key"
        | "select_nth_unstable_by" => 1,
        _ => 0,
    };
    if argument != callback {
        return None;
    }
    let part = match (kind, index) {
        (Container::Wrapper, 0) => match method {
            "map" | "and_then" | "filter" | "inspect" | "is_some_and" | "is_ok_and"
            | "is_none_or" | "map_or" | "map_or_else" | "take_if" => first,
            "map_err" | "or_else" | "unwrap_or_else" | "inspect_err" | "is_err_and" => {
                parts.get(1)?
            }
            _ => return None,
        },
        (Container::Map, 0 | 1) if method == "retain" => parts.get(index)?,
        (Container::Sequence | Container::Set, 0)
            if matches!(
                method,
                "sort_by_key"
                    | "sort_unstable_by_key"
                    | "sort_by_cached_key"
                    | "retain"
                    | "retain_mut"
                    | "dedup_by_key"
                    | "partition_point"
                    | "binary_search_by"
                    | "binary_search_by_key"
                    | "is_sorted_by_key"
                    | "select_nth_unstable_by_key"
                    | "par_sort_by_key"
                    | "par_sort_unstable_by_key"
            ) =>
        {
            first
        }
        (Container::Sequence, 0 | 1)
            if matches!(
                method,
                "sort_by"
                    | "sort_unstable_by"
                    | "dedup_by"
                    | "is_sorted_by"
                    | "select_nth_unstable_by"
                    | "chunk_by"
                    | "par_sort_by"
                    | "par_sort_unstable_by"
            ) =>
        {
            first
        }
        (Container::Iterator, 0)
            if matches!(
                method,
                "filter"
                    | "map"
                    | "for_each"
                    | "any"
                    | "all"
                    | "find"
                    | "rfind"
                    | "position"
                    | "rposition"
                    | "filter_map"
                    | "flat_map"
                    | "inspect"
                    | "skip_while"
                    | "take_while"
                    | "map_while"
                    | "partition"
                    | "find_map"
                    | "max_by_key"
                    | "min_by_key"
                    | "try_for_each"
                    | "next_if"
            ) =>
        {
            first
        }
        (Container::Iterator, 0 | 1) if matches!(method, "max_by" | "min_by" | "reduce") => first,
        (Container::Iterator, 1) if matches!(method, "fold" | "try_fold" | "scan") => first,
        _ => return None,
    };
    Some(part.to_owned())
}

/// Conversions that keep the type when the type declares no method of that name.
pub(super) fn keeps_type(method: &str) -> bool {
    matches!(
        method,
        "as_deref"
            | "as_mut"
            | "as_ref"
            | "borrow"
            | "borrow_mut"
            | "by_ref"
            | "clone"
            | "deref"
            | "to_owned"
    )
}

/// `Vec<Row>` of the parameter `T` in `struct Content<T: AsRef<[Row]> = Vec<Row>>`.
fn parameter_default<'t>(signature: &'t str, parameter: &str) -> Option<&'t str> {
    let open = signature.find('<')?;
    let close = chains::closing(signature.as_bytes(), open, b'<', b'>')?;
    let own = arguments(&signature[open + 1..close]).find(|own| {
        own.strip_prefix(parameter)
            .is_some_and(|rest| rest.trim_start().starts_with([':', '=']))
    })?;
    let (_, given) = own.rsplit_once('=')?;
    // `T: Iterator<Item = Row>` has no default.
    let balanced = given.matches('<').count() == given.matches('>').count();
    balanced.then(|| given.trim())
}

impl Index<'_> {
    /// The written type as a project type or a standard container with its arguments.
    fn rust_value(
        &self,
        text: &str,
        file: u32,
        scope: Option<u32>,
        this: Option<&Ids>,
    ) -> Result<RustValue, ChainFailure> {
        let text = text.strip_prefix(facts::FULL_TYPE_PREFIX).unwrap_or(text);
        let bare = pointee(text);
        if let Some(known) = bare.strip_prefix(KNOWN_TYPES) {
            let types: Option<Ids> = known.split('+').map(|id| id.parse().ok()).collect();
            return types.map(RustValue::Project).ok_or(ChainFailure::Unknown);
        }
        if let Some(this) = this
            && bare == "Self"
        {
            return Ok(RustValue::Project(this.clone()));
        }
        if let Some(this) = this
            && let Some(name) = bare.strip_prefix("Self::")
        {
            let _guard = DepthGuard::enter().ok_or(ChainFailure::Unknown)?;
            let (declared, file, scope) = self
                .rust_agreed_type(this, name)
                .ok_or(ChainFailure::Unknown)?;
            return self.rust_value(declared, file, scope, Some(this));
        }
        let named = if bare.starts_with(['(', '[']) {
            None
        } else {
            // `Mutex<Pool>` is the lock, `type_name` would name the value inside.
            let head = bare.split('<').next().unwrap_or(bare);
            let name = match rust::path_name(head) {
                lock @ ("Mutex" | "RwLock") => lock.to_owned(),
                _ => crate::extract::engine::type_name(text),
            };
            if let Some(types) = self.rust_owner_bound(file, scope, &name) {
                return if types.is_empty() {
                    Err(ChainFailure::External)
                } else {
                    Ok(RustValue::Project(types))
                };
            }
            self.resolve_type(file, None, scope, &name)
        };
        // A path through a module of the project (`crate::custom::Vec<T>`, a local `mod std`)
        // names the project's type, never the standard one.
        if self.rust_project_path(file, bare) {
            return match named {
                Some((types, Confidence::Exact)) => Ok(RustValue::Project(types)),
                _ => Err(ChainFailure::External),
            };
        }
        if let Some((kind, _)) = container(text) {
            let standard = match &named {
                None => true,
                // A fallback by name alone cannot shadow the standard type.
                Some((_, Confidence::Inferred)) => true,
                Some((types, _)) => {
                    kind == Container::Wrapper
                        && types.iter().all(|&symbol| self.rust_result_alias(symbol))
                }
            };
            if standard {
                return Ok(RustValue::Written {
                    text: text.to_owned(),
                    file,
                    scope,
                    this: this.cloned(),
                });
            }
        }
        if let Some((types, _)) = named {
            if let &[symbol] = types.as_slice()
                && let Some(text) = self.rust_standard_alias(symbol, bare)
            {
                return Ok(RustValue::Written {
                    text,
                    file,
                    scope,
                    this: this.cloned(),
                });
            }
            if let &[symbol] = types.as_slice()
                && let Some(inner) = bare
                    .split_once('<')
                    .and_then(|(_, inner)| inner.strip_suffix('>'))
                && let record = &self.symbols[symbol as usize]
                && self.rust_specialized.contains(&(record.file, record.name))
                && let Some(argument) = arguments(inner).next()
            {
                let argument = crate::extract::engine::type_name(argument);
                return Ok(RustValue::Applied { types, argument });
            }
            return Ok(RustValue::Project(types));
        }
        let mut project = bare
            .split_once('<')
            .and_then(|(_, inner)| inner.strip_suffix('>'))
            .into_iter()
            .flat_map(arguments)
            .filter_map(|argument| {
                let name = crate::extract::engine::type_name(pointee(argument));
                self.resolve_type(file, None, scope, &name)
            });
        match (project.next(), project.next()) {
            (Some((argument, Confidence::Exact)), None) => Ok(RustValue::Foreign {
                argument,
                reached: false,
            }),
            _ => Err(ChainFailure::External),
        }
    }

    /// Whether a written path starts at a module of the project: `crate::custom::Vec<T>`, or
    /// `std::Vec<T>` behind a local `mod std`.
    pub(super) fn rust_project_path(&self, file: u32, written: &str) -> bool {
        let path = written.split('<').next().unwrap_or(written);
        path.split_once("::").is_some_and(|(root, _)| {
            let root = root.trim();
            if matches!(root, "crate" | "self" | "super") {
                return true;
            }
            // `use std::io::{self, Read};` beside a module `io` of the crate.
            let standard = self.facts(file).is_some_and(|facts| {
                facts.imports.iter().any(|import| {
                    let mut path = import.spec.split("::");
                    let named = |name: &Name| name.as_str() == root;
                    matches!(path.next(), Some("std" | "core" | "alloc"))
                        && (import.alias.as_ref().is_some_and(named)
                            || import.names.iter().any(named)
                            || path.last() == Some(root))
                })
            });
            !standard
                && (self.facts(file).is_some_and(|facts| {
                    facts
                        .symbols
                        .iter()
                        .any(|symbol| symbol.kind() == SymKind::Mod && *symbol.name == *root)
                }) || matches!(self.rust_path(file, &[root]), Some(Target::Module(_))))
        })
    }

    /// Member `name` of the project type inside a generic value of another crate:
    /// `response.body_mut().read_to_string()` on a `Response<Body>`.
    pub(super) fn rust_foreign_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        steps: &[Step<'_>],
    ) -> Option<Outcome> {
        let name = reference.name.as_str();
        if is_common_member(name) || !self.by_name.contains_key(name) {
            return None;
        }
        match self.rust_chain(file, imports, reference, steps) {
            Ok(RustValue::Foreign {
                argument,
                reached: true,
            }) => self.chain_targets(&argument, name),
            _ => None,
        }
    }

    /// `type Result<T> = std::result::Result<T, Error>` stays a standard result.
    fn rust_result_alias(&self, symbol: u32) -> bool {
        let record = &self.symbols[symbol as usize];
        record.kind == SymKind::Alias
            && record
                .signature
                .split_once('=')
                .is_some_and(|(left, right)| {
                    let parameter = left
                        .split_once('<')
                        .and_then(|(_, inner)| inner.split([',', '>', '=', ':']).next())
                        .map(str::trim);
                    container(right.trim().trim_end_matches(';')).is_some_and(|(kind, parts)| {
                        kind == Container::Wrapper && parts.first().copied() == parameter
                    })
                })
    }

    /// `ZipResult<Archive>` under `type ZipResult<T> = Result<T, Error>` as `Result<Archive>`.
    fn rust_standard_alias(&self, symbol: u32, written: &str) -> Option<String> {
        if !self.rust_result_alias(symbol) {
            return None;
        }
        let (_, target) = self.symbols[symbol as usize].signature.split_once('=')?;
        let (head, _) = target.trim().split_once('<')?;
        let (_, inner) = written.split_once('<')?;
        let first = arguments(inner.strip_suffix('>')?).next()?;
        Some(format!("{head}<{first}>"))
    }

    /// Trait bounds of a generic parameter declared by the item at `scope` or around it.
    pub(super) fn rust_owner_bound(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
    ) -> Option<Ids> {
        let imports = self.file_imports.get(file as usize)?;
        let mut current = scope;
        while let Some(scope) = current {
            if let Some(types) = self.rust_generic_bound_types(file, imports, Some(scope), name) {
                return Some(types);
            }
            current = self.facts(file)?.symbols.get(scope as usize)?.parent;
        }
        None
    }

    /// Declared result of `symbol` with `Self` read as `this`.
    fn rust_declared_result(
        &self,
        symbol: u32,
        this: Option<&Ids>,
    ) -> Result<RustValue, ChainFailure> {
        let result = *self.returns.get(&symbol).ok_or(ChainFailure::Unknown)?;
        let file = self.symbols[symbol as usize].file;
        let scope = Some(symbol - self.base[file as usize]);
        self.rust_value(result, file, scope, this)
    }

    /// Follows the steps behind the first one; a closure parameter reads the call before it.
    pub(super) fn rust_steps(
        &self,
        mut value: RustValue,
        steps: &[Step<'_>],
        site: Site,
    ) -> Result<RustValue, ChainFailure> {
        let mut rest = steps;
        while let Some((step, tail)) = rest.split_first() {
            if let Some(next) = tail.first()
                && let Some(index) = next.name.strip_prefix(facts::STEP_CLOSURE_PARAMETER)
            {
                let (argument, index) = index.split_once(':').unwrap_or(("0", index));
                let argument = argument.parse().map_err(|_| ChainFailure::Unknown)?;
                let index = index.parse().map_err(|_| ChainFailure::Unknown)?;
                value = match value {
                    // `table.find(|entry| ..)` hands over what the table holds.
                    RustValue::Foreign { argument, .. } => RustValue::Foreign {
                        argument,
                        reached: true,
                    },
                    _ => self.rust_part(&value, |kind, parts| {
                        closure_parameter(kind, parts, step.name, argument, index)
                    })?,
                };
                rest = &tail[1..];
                continue;
            }
            value = self.rust_step(value, *step, site)?;
            rest = tail;
        }
        Ok(value)
    }

    /// Reads one part of a container value.
    fn rust_part(
        &self,
        value: &RustValue,
        part: impl Fn(Container, &[&str]) -> Option<String>,
    ) -> Result<RustValue, ChainFailure> {
        let (text, file, scope, this) = match value {
            RustValue::Written {
                text,
                file,
                scope,
                this,
            } => (text, file, scope, this),
            RustValue::Foreign { .. } => return Err(ChainFailure::External),
            RustValue::Project(_) | RustValue::Applied { .. } | RustValue::Standard => {
                return Err(ChainFailure::Unknown);
            }
        };
        let (kind, parts) = container(text).ok_or(ChainFailure::Unknown)?;
        let text = part(kind, &parts).ok_or(ChainFailure::Unknown)?;
        if text == "_" {
            return Err(ChainFailure::Unknown);
        }
        self.rust_value(&text, *file, *scope, this.as_ref())
    }

    /// The value behind a lock guard, which passes every other member on to it.
    fn rust_guarded(&self, value: RustValue) -> Result<RustValue, ChainFailure> {
        match &value {
            RustValue::Written { text, .. }
                if text.contains("Guard<")
                    && container(text).is_some_and(|(kind, _)| kind == Container::Guard) =>
            {
                self.rust_unwrapped(&value)
            }
            _ => Ok(value),
        }
    }

    /// The value inside an `Option` or `Result`.
    fn rust_unwrapped(&self, value: &RustValue) -> Result<RustValue, ChainFailure> {
        self.rust_part(value, |kind, parts| {
            matches!(kind, Container::Wrapper | Container::Guard)
                .then(|| parts.first().map(|part| (*part).to_owned()))
                .flatten()
        })
    }

    /// The result of `value.map(Object::as_dict)` or `value.and_then(|o| o.dict().ok())`, whose
    /// type is what the callback gives back.
    fn rust_callback(&self, value: &RustValue, step: Step<'_>, site: Site) -> Option<RustValue> {
        if step.callback.is_empty() || step.callback.starts_with("::<") {
            return None;
        }
        let item;
        let (kind, parts) = match value {
            RustValue::Written { text, .. } => container(text)?,
            RustValue::Project(types) if self.rust_adapts(types, step.name) => {
                item = self.rust_custom_item(types)?.0;
                (Container::Iterator, vec![item])
            }
            _ => return None,
        };
        if !matches!(kind, Container::Wrapper | Container::Iterator) {
            return None;
        }
        let _guard = DepthGuard::enter()?;
        let shape = crate::domain::rust_text::callback_shape(step.callback)?;
        let imports = self.file_imports.get(site.file as usize)?;
        let given = || {
            let argument = usize::from(matches!(step.name, "map_or" | "map_or_else"));
            let text = closure_parameter(kind, &parts, step.name, argument, 0)?;
            match value {
                RustValue::Written {
                    file, scope, this, ..
                } => self.rust_value(&text, *file, *scope, this.as_ref()),
                RustValue::Project(types) => self.rust_item(types),
                _ => return None,
            }
            .ok()
        };
        let result = match shape.strip_prefix('|') {
            Some(closure) => {
                let (parameter, body) = closure.split_once('|')?;
                let steps = chains::receiver_steps(body)?;
                let (head, rest) = steps.split_first()?;
                if head.name == parameter && !head.call {
                    let given = (0..head.tries)
                        .try_fold(given()?, |value, _| self.rust_unwrapped(&value))
                        .ok()?;
                    self.rust_steps(given, rest, site)
                } else {
                    let reference = receiver_call("", site.scope, site.line, site.byte);
                    self.rust_chain(site.file, imports, &reference, &steps)
                }
                .ok()?
            }
            None if matches!(shape.as_str(), "Some" | "Ok") => {
                self.rust_held(given()?, "Option<", ">", site)?
            }
            None => self
                .rust_call(
                    site.file,
                    imports,
                    site.scope,
                    (site.line, site.byte),
                    &shape,
                )
                .ok()?,
        };
        match (kind, step.name) {
            (_, "map_or" | "map_or_else" | "find_map") | (Container::Wrapper, "and_then") => {
                Some(result)
            }
            (Container::Wrapper, "map") => self.rust_held(result, "Option<", ">", site),
            (Container::Iterator, "map") => self.rust_held(result, "Iterator<Item = ", ">", site),
            (Container::Iterator, "filter_map" | "map_while" | "flat_map") => {
                let item = Step {
                    name: facts::STEP_ITEM,
                    call: false,
                    tries: 0,
                    callback: "",
                    arguments: "",
                    made: false,
                };
                let result = self.rust_step(result, item, site).ok()?;
                self.rust_held(result, "Iterator<Item = ", ">", site)
            }
            _ => None,
        }
    }

    /// The result of `extensions.get::<Limits>()`, whose type the call names itself. The value it
    /// is called on only tells what `_` stands for.
    fn rust_named_result(
        &self,
        value: &RustValue,
        step: Step<'_>,
        site: Site,
    ) -> Option<RustValue> {
        let named = step.callback.strip_prefix("::<")?.strip_suffix('>')?;
        let text = match step.name {
            "collect" => {
                if let RustValue::Written {
                    text,
                    file,
                    scope,
                    this,
                } = value
                    && named.ends_with("<_>")
                    && let Some((Container::Iterator, parts)) = container(text)
                {
                    let text = named.replace("<_>", &format!("<{}>", parts.first()?));
                    return self.rust_value(&text, *file, *scope, this.as_ref()).ok();
                }
                named.to_owned()
            }
            "sum" | "product" => named.to_owned(),
            "parse" | "downcast" => format!("Result<{named}>"),
            "get" | "get_mut" | "remove" | "insert" | "downcast_ref" | "downcast_mut" => {
                format!("Option<{named}>")
            }
            _ => return None,
        };
        let this = self.owner_type(site.file, site.scope);
        self.rust_value(&text, site.file, site.scope, this.as_ref())
            .ok()
    }

    /// The method `name` of a finished value whose type has one for each argument.
    pub(super) fn rust_applied_target(&self, value: &RustValue, name: &str) -> Option<u32> {
        let RustValue::Applied { types, argument } = value else {
            return None;
        };
        let &[owner] = types.as_slice() else {
            return None;
        };
        self.rust_applied_member(&self.members(owner, name), argument)
    }

    /// The method behind `a + b`: only a known project type of `a` proves it, every other operator
    /// belongs to the language or another crate.
    pub(super) fn rust_operator(&self, file: u32, imports: &Imports, reference: &Ref) -> Outcome {
        let name = reference.name.as_str();
        if !self.by_name.contains_key(name) {
            return Outcome::External;
        }
        let called = || {
            let steps = chains::indexed_steps(reference.qualifier.as_deref()?)?;
            let value = self.rust_chain(file, imports, reference, &steps).ok()?;
            if let Some(method) = self.rust_applied_target(&value, name) {
                return Some(pick(&[method], Confidence::Inferred));
            }
            let types = self.rust_project_types(Ok(value)).ok()?;
            self.chain_targets(&types, name)
        };
        called().unwrap_or(Outcome::External)
    }

    /// Whether a project iterator leaves `name` to the standard trait.
    fn rust_adapts(&self, types: &Ids, name: &str) -> bool {
        types
            .iter()
            .all(|&owner| self.members(owner, name).is_empty())
    }

    /// `value` as the argument of a standard container.
    fn rust_held(
        &self,
        value: RustValue,
        open: &str,
        close: &str,
        site: Site,
    ) -> Option<RustValue> {
        match value {
            RustValue::Project(types) | RustValue::Applied { types, .. } => {
                let types: Vec<String> = types.iter().map(u32::to_string).collect();
                Some(RustValue::Written {
                    text: format!("{open}{KNOWN_TYPES}{}{close}", types.join("+")),
                    file: site.file,
                    scope: site.scope,
                    this: None,
                })
            }
            RustValue::Written {
                text,
                file,
                scope,
                this,
            } => Some(RustValue::Written {
                text: format!("{open}{}{close}", pointee(&text)),
                file,
                scope,
                this,
            }),
            RustValue::Standard | RustValue::Foreign { .. } => None,
        }
    }

    pub(super) fn rust_step(
        &self,
        value: RustValue,
        step: Step<'_>,
        site: Site,
    ) -> Result<RustValue, ChainFailure> {
        let (value, argument) = match value {
            RustValue::Applied { types, argument } => (RustValue::Project(types), Some(argument)),
            value => (value, None),
        };
        if !matches!(&value, RustValue::Project(types) if !self.rust_adapts(types, step.name))
            && let Some(named) = self.rust_named_result(&value, step, site)
        {
            return (0..step.tries).try_fold(named, |value, _| self.rust_unwrapped(&value));
        }
        if let RustValue::Foreign { argument, .. } = value {
            return Ok(RustValue::Foreign {
                argument,
                reached: true,
            });
        }
        let value = if step.call
            && matches!(step.name, "unwrap" | "expect" | "unwrap_or_else" | "ok")
            || step.name == facts::STEP_INNER
        {
            value
        } else {
            self.rust_guarded(value)?
        };
        if let Some(mapped) = self.rust_callback(&value, step, site) {
            return (0..step.tries).try_fold(mapped, |value, _| self.rust_unwrapped(&value));
        }
        let mut value = if let Some(position) = step.name.strip_prefix(facts::STEP_TUPLE_PART) {
            self.rust_tuple_part(&value, position)?
        } else if !step.call && step.name.bytes().all(|byte| byte.is_ascii_digit()) {
            match &value {
                RustValue::Project(types) => self.rust_field(types, step.name, site)?,
                _ => self.rust_tuple_part(&value, step.name)?,
            }
        } else if step.name == facts::STEP_ITEM {
            match &value {
                RustValue::Project(types) => self.rust_item(types)?,
                RustValue::Written { .. } => self.rust_part(&value, |kind, parts| match kind {
                    Container::Map => Some(format!("({}, {})", parts.first()?, parts.get(1)?)),
                    Container::Tuple | Container::Lock | Container::Weak | Container::Once => None,
                    _ => parts.first().map(|part| (*part).to_owned()),
                })?,
                _ => return Err(ChainFailure::Unknown),
            }
        } else if step.name == facts::STEP_INDEX
            && let RustValue::Project(types) = &value
        {
            // `config["name"]` calls the `index` of the project's `impl Index`.
            if self.rust_adapts(types, "index") {
                return Err(ChainFailure::Unknown);
            }
            self.rust_method(types, "index", argument)?
        } else if step.name == facts::STEP_INDEX {
            self.rust_part(&value, |kind, parts| match kind {
                Container::Map => parts.get(1).map(|part| (*part).to_owned()),
                Container::Sequence => parts.first().map(|part| (*part).to_owned()),
                _ => None,
            })?
        } else if step.name == facts::STEP_INNER {
            self.rust_unwrapped(&value)?
        } else {
            match &value {
                RustValue::Project(types) if step.call => {
                    self.rust_method(types, step.name, argument)?
                }
                RustValue::Project(types) => self.rust_field(types, step.name, site)?,
                RustValue::Written { .. } if !step.call => return Err(ChainFailure::External),
                RustValue::Written {
                    text,
                    file,
                    scope,
                    this,
                } => {
                    let (kind, parts) = container(text).ok_or(ChainFailure::Unknown)?;
                    match method_result(kind, &parts, step.name) {
                        Some(text) => self.rust_value(&text, *file, *scope, this.as_ref())?,
                        None => RustValue::Standard,
                    }
                }
                _ => return Err(ChainFailure::Unknown),
            }
        };
        for _ in 0..step.tries {
            value = self.rust_unwrapped(&value)?;
        }
        Ok(value)
    }

    /// Text, file and scope of the associated `type Item = ...` of a project type's
    /// `impl Iterator for Type` block.
    fn rust_custom_item(&self, types: &Ids) -> Option<(&str, u32, Option<u32>)> {
        self.rust_associated_types(types, "Item").next()
    }

    /// The associated type `name` of a project type, when all its `impl` blocks agree on it.
    pub(super) fn rust_agreed_type(
        &self,
        types: &Ids,
        name: &str,
    ) -> Option<(&str, u32, Option<u32>)> {
        let mut found = self.rust_associated_types(types, name);
        let first = found.next()?;
        found.all(|other| other.0 == first.0).then_some(first)
    }

    fn rust_associated_types<'s>(
        &'s self,
        types: &Ids,
        name: &str,
    ) -> impl Iterator<Item = (&'s str, u32, Option<u32>)> {
        let candidates = self.by_name.get(name);
        types.iter().flat_map(move |&type_symbol| {
            let owner = &self.symbols[type_symbol as usize];
            candidates
                .into_iter()
                .flatten()
                .filter_map(move |&candidate| {
                    let alias = &self.symbols[candidate as usize];
                    if alias.kind != SymKind::Alias
                        || alias.file != owner.file
                        // `impl Source for [u8]` stands under the name of the trait.
                        || owner.kind == SymKind::Trait && alias.parent != type_symbol
                        || *self.owner_name(candidate) != *owner.name
                    {
                        return None;
                    }
                    let declared = crate::domain::rust_text::aliased(&alias.signature)?;
                    let scope = Some(candidate - self.base[alias.file as usize]);
                    Some((declared, alias.file, scope))
                })
        })
    }

    /// Iterator item type of a project type: the associated `type Item = ...` of its
    /// `impl Iterator for Type` block. Other associated items stay unknown.
    fn rust_item(&self, types: &Ids) -> Result<RustValue, ChainFailure> {
        let _guard = DepthGuard::enter().ok_or(ChainFailure::Unknown)?;
        let (declared, file, scope) = self.rust_custom_item(types).ok_or(ChainFailure::Unknown)?;
        self.rust_value(declared, file, scope, Some(types))
    }

    fn rust_tuple_part(
        &self,
        value: &RustValue,
        position: &str,
    ) -> Result<RustValue, ChainFailure> {
        let position: usize = position.parse().map_err(|_| ChainFailure::Unknown)?;
        self.rust_part(value, |kind, parts| {
            (kind == Container::Tuple)
                .then(|| parts.get(position).map(|part| (*part).to_owned()))
                .flatten()
        })
    }

    fn rust_field(&self, types: &Ids, name: &str, site: Site) -> Result<RustValue, ChainFailure> {
        let (owner, declared) = types
            .iter()
            .find_map(|&owner| Some((owner, *self.field_types.get(&(owner, name))?)))
            .ok_or(ChainFailure::Unknown)?;
        let file = self.symbols[owner as usize].file;
        let scope = Some(owner - self.base[file as usize]);
        let value = self.rust_value(declared, file, scope, Some(types));
        // `impl<M: Matcher> Core<M>` bounds the parameter that the type leaves open.
        if matches!(value, Err(ChainFailure::External))
            && let Some(bound) = self.rust_owner_bound(site.file, site.scope, pointee(declared))
            && !bound.is_empty()
            && self
                .owner_type(site.file, site.scope)
                .is_some_and(|owners| owners.contains(&owner))
        {
            return Ok(RustValue::Project(bound));
        }
        // `impl<T: Matcher> Core<T>` bounds what `struct Core<M>` calls `M`: only the one bounded
        // parameter around the expression can have the method.
        if matches!(value, Err(ChainFailure::External))
            && let Some(scope) = site.scope
            && self
                .rust_generic_parameters
                .get(&(file, owner - self.base[file as usize]))
                .is_some_and(|names| names.iter().any(|name| **name == *pointee(declared)))
            && self
                .owner_type(site.file, site.scope)
                .is_some_and(|owners| owners.contains(&owner))
        {
            let names = self.rust_generic_parameters.get(&(site.file, scope));
            let mut bounds = names
                .into_iter()
                .flatten()
                .filter_map(|name| self.rust_owner_bound(site.file, site.scope, name))
                .filter(|bound| !bound.is_empty());
            if let (Some(bound), None) = (bounds.next(), bounds.next()) {
                return Ok(RustValue::Project(bound));
            }
        }
        // `struct Content<T = Vec<Row>>` holds what the default says unless its user names another
        // type. Inside its own `impl` blocks the parameter stays open.
        if matches!(value, Err(ChainFailure::External))
            && let Some(given) =
                parameter_default(&self.symbols[owner as usize].signature, pointee(declared))
            && !self
                .owner_type(site.file, site.scope)
                .is_some_and(|owners| owners.contains(&owner))
        {
            return self.rust_value(given, file, scope, None);
        }
        value
    }

    fn rust_method(
        &self,
        types: &Ids,
        name: &str,
        argument: Option<String>,
    ) -> Result<RustValue, ChainFailure> {
        let members = types
            .iter()
            .map(|&owner| self.members(owner, name))
            .find(|members| !members.is_empty())
            .unwrap_or_default();
        let kept = |types: &Ids, argument: Option<String>| match argument {
            Some(argument) => RustValue::Applied {
                types: types.clone(),
                argument,
            },
            None => RustValue::Project(types.clone()),
        };
        let member = match members.as_slice() {
            [] => None,
            &[only] => Some(only),
            several => {
                // `impl Builder<Ready>` and `impl Builder<Open>` can give different results.
                let result = |member: &u32| self.returns.get(member);
                let chosen = argument
                    .as_deref()
                    .and_then(|argument| self.rust_applied_member(several, argument));
                if chosen.is_none()
                    && several
                        .iter()
                        .any(|other| result(other) != result(&several[0]))
                {
                    return Err(ChainFailure::Unknown);
                }
                chosen.or(Some(several[0]))
            }
        };
        match member {
            Some(member)
                if self
                    .returns
                    .get(&member)
                    .is_some_and(|text| pointee(text) == "Self") =>
            {
                Ok(kept(types, argument))
            }
            Some(member) => self.rust_declared_result(member, Some(types)),
            None if keeps_type(name) => Ok(kept(types, argument)),
            None => {
                // Standard iterator adapters and consumers on a custom project iterator
                // keep its associated `Item` type.
                let (item, file, scope) =
                    self.rust_custom_item(types).ok_or(ChainFailure::Unknown)?;
                let result = method_result(Container::Iterator, &[item], name)
                    .ok_or(ChainFailure::Unknown)?;
                self.rust_value(&result, file, scope, Some(types))
            }
        }
    }

    /// Value of the first step of a chain: a variable, a constant, a call or `self`.
    pub(super) fn rust_head(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        first: Step<'_>,
    ) -> Result<RustValue, ChainFailure> {
        let scope = reference.scope;
        let value = if first.call {
            self.rust_call(
                file,
                imports,
                scope,
                (reference.line, reference.byte),
                first.name,
            )?
        } else if let Some(binding) =
            self.binding(file, scope, first.name, reference.line, reference.byte)
        {
            self.rust_binding(file, imports, scope, binding)?
        } else if matches!(first.name, "self" | "Self") {
            RustValue::Project(self.owner_type(file, scope).ok_or(ChainFailure::Unknown)?)
        } else if let Some(value) = self.rust_path_value(file, imports, scope, first.name) {
            value?
        } else {
            match self.rust_constant(file, imports, first.name) {
                Some(value) => value?,
                None => self
                    .resolve_type(file, Some(imports), scope, first.name)
                    .map(|(types, _)| RustValue::Project(types))
                    .ok_or(ChainFailure::Unknown)?,
            }
        };
        // The marks behind the first step unwrap its value.
        (0..first.tries).try_fold(value, |value, _| self.rust_unwrapped(&value))
    }

    /// Value of a path: the enum of the variant `Flag::Left`, the type of the constant
    /// `Self::MAGIC`.
    pub(super) fn rust_path_value(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        path: &str,
    ) -> Option<Result<RustValue, ChainFailure>> {
        let (qualifier, name) = rust::split_path(path)?;
        let valued = |&&symbol: &&u32| {
            matches!(
                self.symbols[symbol as usize].kind,
                SymKind::Const | SymKind::Var
            )
        };
        self.by_name.get(name)?.iter().find(valued)?;
        let found = if qualifier == "Self" {
            let owners = self.owner_type(file, scope)?;
            owners
                .iter()
                .flat_map(|&owner| self.members(owner, name))
                .collect()
        } else {
            self.qualified_symbols(file, Some(imports), scope, qualifier, name)?
        };
        let &[symbol] = found.as_slice() else {
            return None;
        };
        let owner = self.symbols[symbol as usize].parent;
        if owner != NONE && self.symbols[owner as usize].kind == SymKind::Enum {
            return Some(Ok(RustValue::Project(smallvec::smallvec![owner])));
        }
        self.rust_declared_constant(symbol)
    }

    /// Value of a variable, computed once per file and scope.
    pub(super) fn rust_binding(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Result<RustValue, ChainFailure> {
        // Names that several `use` lines bind read their imports by line.
        let index = self
            .facts(file)
            .filter(|_| imports.rust_names.is_none())
            .and_then(|facts| facts.bindings.element_offset(binding));
        let Some(index) = index else {
            return self.rust_binding_value(file, imports, scope, binding);
        };
        let key = (file, index, scope);
        if let Some(known) = KNOWN_VALUES.with_borrow(|values| values.get(&key).cloned()) {
            return known;
        }
        let hits = TYPING_LIMIT_HITS.get();
        let value = self.rust_binding_value(file, imports, scope, binding);
        // A use that met the depth limit says nothing about the next one.
        if hits == TYPING_LIMIT_HITS.get() {
            KNOWN_VALUES.with_borrow_mut(|values| values.insert(key, value.clone()));
        }
        value
    }

    /// Value of a variable from what its declaration records.
    fn rust_binding_value(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Result<RustValue, ChainFailure> {
        let _guard = DepthGuard::enter().ok_or(ChainFailure::Unknown)?;
        let recorded = binding.type_name.as_str();
        if let Some(text) = recorded.strip_prefix(facts::FULL_TYPE_PREFIX) {
            let this = self.owner_type(file, scope);
            return self.rust_value(text, file, scope, this.as_ref());
        }
        if let Some(element) = recorded.strip_prefix("elements:") {
            let element = element
                .strip_prefix(facts::FULL_TYPE_PREFIX)
                .unwrap_or(element);
            return Ok(RustValue::Written {
                text: format!("[{element}]"),
                file,
                scope,
                this: self.owner_type(file, scope),
            });
        }
        let reference = receiver_call("", scope, binding.line, binding.value_byte);
        if let Some(collection) = recorded.strip_prefix("range:") {
            let head = Step {
                name: collection,
                call: false,
                tries: 0,
                callback: "",
                arguments: "",
                made: false,
            };
            let item = Step {
                name: facts::STEP_ITEM,
                ..head
            };
            return self.rust_step(
                self.rust_head(file, imports, &reference, head)?,
                item,
                Site::of(file, &reference),
            );
        }
        if recorded.starts_with(facts::CHAIN_QUALIFIER_PREFIX) {
            let steps = chains::receiver_steps(recorded).ok_or(ChainFailure::Unknown)?;
            return self.rust_chain(file, imports, &reference, &steps);
        }
        if let Some((callee, tries)) = chains::call_binding(recorded) {
            let call = Step {
                name: callee,
                call: true,
                tries,
                callback: "",
                arguments: "",
                made: false,
            };
            return self.rust_head(file, imports, &reference, call);
        }
        if recorded.is_empty() {
            return Err(ChainFailure::External);
        }
        match self.binding_type(file, imports, scope, binding) {
            Some((types, _)) => Ok(RustValue::Project(types)),
            None if recorded.starts_with(facts::PATTERN_BINDING) => Err(ChainFailure::Unknown),
            None => Err(ChainFailure::External),
        }
    }

    pub(super) fn rust_chain(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        steps: &[Step<'_>],
    ) -> Result<RustValue, ChainFailure> {
        let (first, rest) = steps.split_first().ok_or(ChainFailure::Unknown)?;
        let site = Site::of(file, reference);
        let direct = self
            .rust_head(file, imports, reference, *first)
            .and_then(|head| self.rust_steps(head, rest, site));
        if direct
            .as_ref()
            .is_ok_and(|value| !matches!(value, RustValue::Foreign { reached: true, .. }))
        {
            return direct;
        }
        // `Request::get(url).body(())?.with_agent(&agent)`: behind values of other crates, an
        // extension method of the project and a type the call names return to a known type.
        rest.iter()
            .enumerate()
            .rev()
            .filter(|(_, step)| step.call)
            .find_map(|(at, step)| {
                let mut value = match self.rust_named_result(&RustValue::Standard, *step, site) {
                    Some(named) => named,
                    None => {
                        let method = self.rust_extension(file, imports, step.name, None)?;
                        self.rust_declared_result(method, None).ok()?
                    }
                };
                for _ in 0..step.tries {
                    value = self.rust_unwrapped(&value).ok()?;
                }
                self.rust_steps(value, &rest[at + 1..], site).ok()
            })
            .map_or(direct, Ok)
    }

    /// Result of `callee()`: the declared result, the type of a constructor call.
    fn rust_call(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        (line, byte): (u32, u32),
        callee: &str,
    ) -> Result<RustValue, ChainFailure> {
        let _guard = DepthGuard::enter().ok_or(ChainFailure::Unknown)?;
        let call = receiver_call(callee, scope, line, byte);
        if let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call)
            && let Some(&(target, _)) = targets.first()
        {
            if self.symbols[target as usize].kind.is_type() {
                return Ok(RustValue::Project(smallvec::smallvec![target]));
            }
            if let Some(result) = self.returns.get(&target) {
                // Several candidates answer only when they agree.
                if targets
                    .iter()
                    .any(|(other, _)| self.returns.get(other) != Some(result))
                {
                    return Err(ChainFailure::Unknown);
                }
                let this = self.rust_owner_of(target);
                return self.rust_declared_result(target, this.as_ref());
            }
        }
        let binding = Binding {
            scope,
            name: String::new().into(),
            type_name: format!("{callee}()").into(),
            line,
            visibility: None,
            value_byte: byte,
            declared: false,
        };
        match self.binding_type(file, imports, scope, &binding) {
            Some((types, _)) => Ok(RustValue::Project(types)),
            None if self.call_result_is_external(file, imports, scope, line, byte, callee) => {
                Err(ChainFailure::External)
            }
            None => Err(ChainFailure::Unknown),
        }
    }

    /// Type whose `impl` holds the function.
    pub(super) fn rust_owner_of(&self, symbol: u32) -> Option<Ids> {
        let file = self.symbols[symbol as usize].file;
        self.owner_type(file, Some(symbol - self.base[file as usize]))
    }

    /// Declared type of a `const` or `static` of this module or an import.
    pub(super) fn rust_constant(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
    ) -> Option<Result<RustValue, ChainFailure>> {
        let symbol = match imports.names.get(name) {
            Some(Target::Symbols(symbols)) => symbols.first().copied(),
            _ => self
                .module_symbol(self.module_of(file), name, None)
                .first()
                .copied(),
        }?;
        self.rust_declared_constant(symbol)
    }

    /// Declared type of the constant `symbol`, `Self` read as the type around it.
    fn rust_declared_constant(&self, symbol: u32) -> Option<Result<RustValue, ChainFailure>> {
        let record = &self.symbols[symbol as usize];
        let local = symbol - self.base[record.file as usize];
        let signature = &self
            .facts(record.file)?
            .symbols
            .get(local as usize)?
            .signature;
        if !matches!(record.kind, SymKind::Const | SymKind::Var) {
            return None;
        }
        let (_, declared) = signature.split_once(':')?;
        let declared = declared.split('=').next()?.trim().trim_end_matches(';');
        let this = self.rust_owner_of(symbol);
        Some(self.rust_value(declared, record.file, None, this.as_ref()))
    }

    /// Project types of a finished value; a standard container has no project member.
    pub(super) fn rust_project_types(
        &self,
        value: Result<RustValue, ChainFailure>,
    ) -> Result<Ids, ChainFailure> {
        match self.rust_guarded(value?)? {
            RustValue::Project(types) | RustValue::Applied { types, .. } => Ok(types),
            RustValue::Written { .. } | RustValue::Standard | RustValue::Foreign { .. } => {
                Err(ChainFailure::External)
            }
        }
    }
}
