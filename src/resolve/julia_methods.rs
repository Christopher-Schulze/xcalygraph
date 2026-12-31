//! The methods that a Julia call can run. A function or constructor is one table of methods over
//! all files of its package; the number and the types of the arguments pick from it. What the text
//! does not tell leaves no method out.

use super::*;

/// Built-in types with every type above them except `Any`. Nothing is decided for a type without a
/// row, and each name on the right has its own.
const BUILTIN: [(&str, &[&str]); 69] = [
    ("Number", &[]),
    ("Real", &["Number"]),
    ("Complex", &["Number"]),
    ("Integer", &["Real", "Number"]),
    ("Rational", &["Real", "Number"]),
    ("AbstractFloat", &["Real", "Number"]),
    ("AbstractIrrational", &["Real", "Number"]),
    ("Irrational", &["AbstractIrrational", "Real", "Number"]),
    ("Bool", &["Integer", "Real", "Number"]),
    ("Signed", &["Integer", "Real", "Number"]),
    ("Unsigned", &["Integer", "Real", "Number"]),
    ("Int", &["Int64", "Signed", "Integer", "Real", "Number"]),
    ("Int64", &["Int", "Signed", "Integer", "Real", "Number"]),
    ("Int8", &["Signed", "Integer", "Real", "Number"]),
    ("Int16", &["Signed", "Integer", "Real", "Number"]),
    ("Int32", &["Signed", "Integer", "Real", "Number"]),
    ("Int128", &["Signed", "Integer", "Real", "Number"]),
    ("BigInt", &["Signed", "Integer", "Real", "Number"]),
    ("UInt", &["UInt64", "Unsigned", "Integer", "Real", "Number"]),
    ("UInt64", &["UInt", "Unsigned", "Integer", "Real", "Number"]),
    ("UInt8", &["Unsigned", "Integer", "Real", "Number"]),
    ("UInt16", &["Unsigned", "Integer", "Real", "Number"]),
    ("UInt32", &["Unsigned", "Integer", "Real", "Number"]),
    ("UInt128", &["Unsigned", "Integer", "Real", "Number"]),
    ("Float16", &["AbstractFloat", "Real", "Number"]),
    ("Float32", &["AbstractFloat", "Real", "Number"]),
    ("Float64", &["AbstractFloat", "Real", "Number"]),
    ("BigFloat", &["AbstractFloat", "Real", "Number"]),
    ("AbstractString", &[]),
    ("String", &["AbstractString"]),
    ("SubString", &["AbstractString"]),
    ("AbstractChar", &[]),
    ("Char", &["AbstractChar"]),
    ("Symbol", &[]),
    ("Nothing", &[]),
    ("Missing", &[]),
    ("Pair", &[]),
    ("Tuple", &[]),
    ("NamedTuple", &[]),
    ("Generator", &[]),
    ("Callable", &[]),
    ("Function", &["Callable"]),
    ("Type", &["DataType", "Callable"]),
    ("DataType", &["Type", "Callable"]),
    ("AbstractArray", &[]),
    ("AbstractVector", &["AbstractArray"]),
    ("AbstractMatrix", &["AbstractArray"]),
    ("DenseArray", &["AbstractArray"]),
    (
        "DenseVector",
        &["DenseArray", "AbstractVector", "AbstractArray"],
    ),
    (
        "DenseMatrix",
        &["DenseArray", "AbstractMatrix", "AbstractArray"],
    ),
    ("Array", &["DenseArray", "AbstractArray"]),
    (
        "Vector",
        &[
            "Array",
            "DenseVector",
            "DenseArray",
            "AbstractVector",
            "AbstractArray",
        ],
    ),
    (
        "Matrix",
        &[
            "Array",
            "DenseMatrix",
            "DenseArray",
            "AbstractMatrix",
            "AbstractArray",
        ],
    ),
    ("AbstractRange", &["AbstractVector", "AbstractArray"]),
    (
        "OrdinalRange",
        &["AbstractRange", "AbstractVector", "AbstractArray"],
    ),
    (
        "AbstractUnitRange",
        &[
            "OrdinalRange",
            "AbstractRange",
            "AbstractVector",
            "AbstractArray",
        ],
    ),
    (
        "UnitRange",
        &[
            "AbstractUnitRange",
            "OrdinalRange",
            "AbstractRange",
            "AbstractVector",
            "AbstractArray",
        ],
    ),
    (
        "StepRange",
        &[
            "OrdinalRange",
            "AbstractRange",
            "AbstractVector",
            "AbstractArray",
        ],
    ),
    (
        "LinRange",
        &["AbstractRange", "AbstractVector", "AbstractArray"],
    ),
    (
        "StepRangeLen",
        &["AbstractRange", "AbstractVector", "AbstractArray"],
    ),
    ("AbstractDict", &[]),
    ("Dict", &["AbstractDict"]),
    ("IdDict", &["AbstractDict"]),
    ("AbstractSet", &[]),
    ("Set", &["AbstractSet"]),
    ("BitSet", &["AbstractSet"]),
    ("Ordering", &[]),
    ("ForwardOrdering", &["Ordering"]),
    ("ReverseOrdering", &["Ordering"]),
];

/// Built-in types that stand for the types below them, some of them of a package.
fn is_open(name: &str) -> bool {
    name.starts_with("Abstract")
        || matches!(
            name,
            "Number"
                | "Real"
                | "Integer"
                | "Signed"
                | "Unsigned"
                | "Callable"
                | "Function"
                | "Ordering"
                | "DenseArray"
                | "DenseVector"
                | "DenseMatrix"
                | "OrdinalRange"
        )
}

/// Whether a value of the built-in type `given` goes to `wanted`; nothing if some values do or a
/// type is unknown. Two types have values in common only if a type stands below both: `Vector`
/// below `Array` and `AbstractVector`.
fn builtin_passes(given: &str, wanted: &str) -> Option<bool> {
    if given == wanted {
        return Some(true);
    }
    let above = builtin(given)?;
    if above.contains(&wanted) {
        return Some(true);
    }
    builtin(wanted)?;
    let shared = BUILTIN.iter().any(|(name, above)| {
        let below = |other: &str| *name == other || above.contains(&other);
        below(given) && below(wanted)
    });
    (!shared).then_some(false)
}

/// The mark of a function that only gives the new name of another one.
pub(super) const DEPRECATED: &str = "@deprecate ";

/// More methods than an answer names; the caller then names none.
const METHODS: usize = 4;

/// Types above a type; longer chains are a cycle.
const CHAIN: usize = 16;

/// The modules of the Julia files. `include` puts a file into the module that says it, and a
/// module that imports `nv` from `Graphs` adds methods to the function of `Graphs`.
#[derive(Default)]
pub(super) struct JuliaModules<'a> {
    /// The file and line that include a file.
    including: HashMap<u32, (u32, u32)>,
    /// The module symbol that a file is included in.
    file: HashMap<u32, u32>,
    /// The module that a name comes from, per importing module symbol.
    imported: HashMap<(u32, &'a str), &'a str>,
}

/// A method as its signature shows it.
struct Method<'t> {
    /// The type parameters of `Table{K, V}(n)`: it runs for as many only, `Table{Int, Row}(3)`.
    /// The text of each one that is no variable, `Table{K, Row}(n) where K`.
    curly: Vec<Option<&'t str>>,
    parameters: Vec<Parameter<'t>>,
    /// Long signatures keep the names of their parameters only.
    whole: bool,
}

#[derive(Clone, Copy)]
struct Parameter<'t> {
    /// The type without its parameters; nothing for any value.
    kind: Option<&'t str>,
    /// The type as it is written.
    written: &'t str,
    /// `AbstractArray{Pair}`, `Tuple{}`: the type alone does not say that a value fits.
    limited: bool,
    optional: bool,
    variadic: bool,
}

/// What the way from a call to its methods leaves behind.
#[derive(Default)]
pub(super) struct Followed {
    /// Names of types that led to other names.
    aliases: usize,
    /// The type parameters that such a name sets: `Forward` of `const MinHeap{T} = Heap{T, Forward}`.
    curly: Vec<Option<String>>,
    /// The call names a type, which of its constructors runs is open.
    pub(super) open: bool,
}

/// What is known of an argument or of the type of a parameter.
#[derive(Clone, Copy, PartialEq)]
enum Kind<'t> {
    Unknown,
    Builtin(&'t str),
    Project(u32),
}

impl<'a> Index<'a> {
    /// The methods for a call that names a function or type of the package; nothing if the
    /// outcome stands as it is.
    pub(super) fn julia_methods(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        forms: &str,
        outcome: &Outcome,
        followed: &mut Followed,
    ) -> Option<Outcome> {
        if forms == "!" {
            let nested = matches!(outcome, Outcome::Targets(targets, _) if targets
                .iter()
                .all(|&(target, _)| self.julia_local(target)));
            return (!nested).then_some(Outcome::External);
        }
        let (curly, forms) = forms
            .strip_prefix('{')
            .and_then(|rest| rest.split_once('}'))
            .map_or((0, forms), |(count, forms)| {
                (count.parse().unwrap_or(0), forms)
            });
        // `const Graph = SimpleGraphs.SimpleGraph`: the call makes a `SimpleGraph`.
        if followed.aliases < 3
            && let Some((meant, set)) =
                self.julia_alias(file, imports, &reference.name, outcome, curly)
        {
            let curly = if set.is_empty() { curly } else { set.len() };
            followed.aliases += 1;
            followed.curly = set;
            let mut renamed = reference.clone();
            renamed.name = meant.into();
            renamed.qualifier = None;
            return self.julia_methods(
                file,
                imports,
                &renamed,
                &format!("{{{curly}}}{forms}"),
                &Outcome::Unresolved,
                followed,
            );
        }
        // `JF.format(s)` behind `import ..JuliaFormatter as JF` or `const JF = JuliaFormatter`
        if let Some(meant) = reference
            .qualifier
            .as_deref()
            .and_then(|qualifier| self.julia_module_alias(file, qualifier))
        {
            let mut renamed = reference.clone();
            renamed.qualifier = Some(meant.into());
            let found = self.module_qualified(file, imports, &renamed, meant);
            let outcome = found.unwrap_or(Outcome::Unresolved);
            return self
                .julia_methods(file, imports, &renamed, forms, &outcome, followed)
                .or(Some(outcome));
        }
        // `Structures.push!(s, 1)` names the package or module.
        let named = reference.qualifier.as_deref().map(|qualifier| {
            let module = qualifier.rsplit('.').next().unwrap_or(qualifier);
            self.module_symbols(module, FileType::Julia)
        });
        if named.as_ref().is_some_and(|modules| modules.is_empty()) {
            return None;
        }
        if let Outcome::Targets(targets, _) = outcome {
            // A function of the enclosing function hides the package's.
            if targets.iter().any(|&(target, _)| {
                self.symbols.get(target as usize).is_none_or(|symbol| {
                    // `MinHeap(xs) = ..` gives `const MinHeap{T} = ..` a constructor.
                    let named = symbol.kind == SymKind::Const
                        && own_parameters(symbol.signature.as_str()) > 0;
                    self.file_type(symbol.file) != Some(FileType::Julia)
                        || !(named || symbol.kind.is_callable() || symbol.kind.is_type())
                        || self.julia_local(target)
                })
            }) {
                return None;
            }
        } else if named.is_none() && !matches!(outcome, Outcome::Ambiguous | Outcome::Unresolved) {
            return None;
        }
        let mut candidates =
            self.julia_candidates(file, imports, &reference.name, named.as_deref());
        self.julia_same_function(file, imports, reference, &mut candidates);
        let forms: Vec<&str> = forms.split(',').filter(|form| !form.is_empty()).collect();
        let arguments: Vec<Kind> = forms
            .iter()
            .map(|form| self.julia_argument(file, imports, reference, form))
            .collect();
        let mut accepting: Vec<(u32, Option<Method>)> = Vec::new();
        let (mut plain_type, mut made) = (None, None);
        let extended = format!("{JULIA_BASE_MODULE}.{}(", reference.name);
        for &candidate in &candidates {
            let symbol = &self.symbols[candidate as usize];
            if symbol.kind.is_type() {
                made = made.or(Some(candidate));
                let constructed = candidates.iter().any(|&other| {
                    let other = &self.symbols[other as usize];
                    other.parent == candidate && other.kind.is_callable()
                });
                if !constructed && symbol.kind == SymKind::Struct {
                    plain_type = plain_type.or(Some(candidate));
                }
                continue;
            }
            // `function density end` declares the function and runs nothing.
            if !symbol.signature.contains('(') {
                made = made.or(Some(candidate));
                continue;
            }
            let method = method(&symbol.signature, &symbol.name);
            let deprecated = symbol.signature.contains(DEPRECATED);
            let runs = method.as_ref().map_or(!deprecated, |method| {
                if method.curly.len() != curly || !takes(method, reference.arity) {
                    return false;
                }
                // `Heap{T, Reverse}()` is no `Heap{Int, Forward}()`.
                if followed
                    .curly
                    .iter()
                    .zip(&method.curly)
                    .any(|(set, wanted)| {
                        let set = set.as_deref().zip(*wanted);
                        set.is_some_and(|(set, wanted)| {
                            self.julia_same_type(symbol.file, candidate, set, wanted) == Some(false)
                        })
                    })
                {
                    return false;
                }
                let mut proven = false;
                for (position, &argument) in arguments.iter().enumerate() {
                    let Some(parameter) = method.at(position) else {
                        break;
                    };
                    let mut wanted = Vec::new();
                    self.julia_kinds(symbol.file, candidate, &parameter, 0, &mut wanted);
                    let passes: Vec<Option<bool>> = wanted
                        .iter()
                        .map(|&wanted| self.julia_passes(argument, wanted))
                        .collect();
                    if passes.iter().all(|passes| *passes == Some(false)) {
                        return false;
                    }
                    proven |= wanted.iter().zip(passes).any(|(wanted, passes)| {
                        passes == Some(true) && matches!(wanted, Kind::Project(_))
                    });
                }
                // `Base.copy(s::Stack)` adds to a function of Julia, which takes anything, and the
                // name of a deprecated function may be one of Julia as well.
                proven || !deprecated && !symbol.signature.contains(&extended)
            });
            if runs {
                accepting.push((candidate, method));
            }
        }
        let accepting: Ids = accepting
            .iter()
            .filter(|(candidate, method)| {
                !accepting.iter().any(|(other, stricter)| {
                    other != candidate
                        && method.as_ref().zip(stricter.as_ref()).is_some_and(
                            |(method, stricter)| {
                                self.julia_stricter(
                                    (*other, stricter),
                                    (*candidate, method),
                                    &arguments,
                                    &followed.curly,
                                )
                            },
                        )
                })
            })
            .map(|&(candidate, _)| candidate)
            .collect();
        match (accepting.as_slice(), plain_type) {
            // The constructor that Julia makes for a type without one.
            ([], Some(made)) => Some(targets_of(&[made], Confidence::Exact)),
            ([], None) => candidates
                .iter()
                .all(|&candidate| {
                    let signature = self.symbols[candidate as usize].signature;
                    signature.contains(&extended) || signature.contains(DEPRECATED)
                })
                .then_some(Outcome::External),
            ([only], _) => Some(targets_of(&[*only], Confidence::Exact)),
            (all, _) if all.len() <= METHODS => Some(targets_of(all, Confidence::Inferred)),
            // Whichever constructor runs, the call uses the type, and every method belongs to the
            // declared function; else the method that takes whatever the others take says what the
            // call does.
            (all, _) => match made {
                Some(made) => {
                    followed.open = self.symbols[made as usize].kind.is_type();
                    Some(targets_of(&[made], Confidence::Exact))
                }
                None => self
                    .julia_general(all, arguments.len().max(1))
                    .map(|general| targets_of(&[general], Confidence::Inferred)),
            },
        }
    }

    /// The module of the project that a file calls by another name.
    fn julia_module_alias(&self, file: u32, name: &str) -> Option<&'a str> {
        if !is_identifier(name) || !self.module_symbols(name, FileType::Julia).is_empty() {
            return None;
        }
        let facts = self.facts(file)?;
        let imported = facts.imports.iter().find_map(|import| {
            let own = import.alias.as_deref() == Some(name);
            own.then(|| import.spec.as_str())
        });
        let meant = imported.or_else(|| {
            let mut named = self.by_name.get(name)?.iter();
            named.find_map(|&symbol| {
                let record = &self.symbols[symbol as usize];
                let own = record.kind == SymKind::Const
                    && package(&self.input.files[record.file as usize].path)
                        == package(&self.input.files[file as usize].path);
                let signature: &'a str = record.signature.as_str();
                own.then(|| signature.split_once('='))?
                    .map(|(_, meant)| meant.trim())
            })
        })?;
        let last = meant.trim_start_matches('.').rsplit('.').next()?;
        let known = is_identifier(last) && !self.module_symbols(last, FileType::Julia).is_empty();
        (known && last != name).then_some(last)
    }

    /// The type behind a constant that only gives it another name, and the parameters that the
    /// constant sets, with nothing for those of a call; none if it writes no parameters.
    fn julia_alias(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
        outcome: &Outcome,
        curly: usize,
    ) -> Option<(&str, Vec<Option<String>>)> {
        let constant = match outcome {
            // `MinHeap{Int}()` never runs `MinHeap(xs)`, which has no parameters.
            Outcome::Targets(targets, _) if curly == 0 => match targets.as_slice() {
                [(target, _)] => *target,
                _ => return None,
            },
            _ => {
                if !name.starts_with(char::is_uppercase) {
                    return None;
                }
                let visible = |other: u32| {
                    other == file || imports.files.iter().any(|&(_, target)| target == other)
                };
                let own = package(&self.input.files[file as usize].path);
                let mut constants = self.by_name.get(name)?.iter().copied().filter(|&symbol| {
                    let symbol = &self.symbols[symbol as usize];
                    self.file_type(symbol.file) == Some(FileType::Julia)
                        && (curly == 0 || !symbol.kind.is_callable())
                        && (visible(symbol.file)
                            || package(&self.input.files[symbol.file as usize].path) == own)
                });
                let constant = constants.next()?;
                if constants.next().is_some() {
                    return None;
                }
                constant
            }
        };
        let symbol = self
            .symbols
            .get(constant as usize)
            .filter(|symbol| symbol.kind == SymKind::Const)?;
        let signature = symbol.signature.as_str();
        // `MinHeap(xs)` leaves the parameter of `const MinHeap{T} = Heap{T, Forward}` open.
        if curly < own_parameters(signature) {
            return None;
        }
        let (name_of, value) = signature.split_once('=')?;
        let value = value.split('#').next().unwrap_or(value).trim();
        let own = curly_of(name_of).unwrap_or_default();
        let set = curly_of(value).unwrap_or_default().into_iter();
        let set = set
            .map(|text| (!own.contains(&text)).then(|| text.to_owned()))
            .collect();
        let path = head(value);
        let meant = path.rsplit('.').next().unwrap_or(path);
        (is_julia_nominal_type(path) && meant != name && meant.starts_with(char::is_uppercase))
            .then_some((meant, set))
    }

    fn julia_modules(&self) -> &JuliaModules<'a> {
        self.julia.get_or_init(|| {
            let mut modules = JuliaModules::default();
            let mut including: HashMap<u32, (u32, u32)> = HashMap::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) != Some(FileType::Julia) {
                    continue;
                }
                let Some(facts) = self.facts(file) else {
                    continue;
                };
                for import in &facts.imports {
                    if import.spec.ends_with(".jl") {
                        if let Some(target) = self.file_by_path(file, &import.spec) {
                            including.entry(target).or_insert((file, import.line));
                        }
                        continue;
                    }
                    let Some(module) = self.julia_module_at(file, import.line) else {
                        continue;
                    };
                    let from = import.spec.rsplit('.').next().unwrap_or(&import.spec);
                    for name in &import.names {
                        modules.imported.insert((module, name.as_str()), from);
                    }
                }
            }
            for &included in including.keys() {
                let mut current = included;
                for _ in 0..including.len() {
                    let Some(&(file, line)) = including.get(&current) else {
                        break;
                    };
                    if let Some(module) = self.julia_module_at(file, line) {
                        modules.file.insert(included, module);
                        break;
                    }
                    current = file;
                }
            }
            modules.including = including;
            modules
        })
    }

    /// The innermost module of a file around a line.
    fn julia_module_at(&self, file: u32, line: u32) -> Option<u32> {
        let from = self.base[file as usize];
        let count = self.facts(file)?.symbols.len() as u32;
        (from..from + count)
            .filter(|&symbol| {
                let symbol = &self.symbols[symbol as usize];
                symbol.kind == SymKind::Mod && symbol.line <= line && line <= symbol.end_line
            })
            .max_by_key(|&symbol| self.symbols[symbol as usize].line)
    }

    /// The module a method or a call belongs to.
    fn julia_module_of(&self, file: u32, mut symbol: Option<u32>) -> Option<u32> {
        while let Some(current) = symbol {
            let record = &self.symbols[current as usize];
            if record.kind == SymKind::Mod {
                return Some(current);
            }
            symbol = (record.parent != NONE).then_some(record.parent);
        }
        self.julia_modules().file.get(&file).copied()
    }

    /// Keeps the methods of the one function that the call means: `gdistances` of `Parallel` is
    /// another function than the one of `Graphs`, but `nv` of a module that imports it is not.
    fn julia_same_function(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        methods: &mut Ids,
    ) {
        if methods.len() < 2 {
            return;
        }
        let modules = self.julia_modules();
        let name = reference.name.as_str();
        let named = |module: Option<u32>| {
            module.map_or("", |module| self.symbols[module as usize].name.as_str())
        };
        // The module whose function a method adds to.
        let home = |method: u32| {
            let symbol = &self.symbols[method as usize];
            if let Some(at) = symbol.signature.find(&format!(".{name}(")) {
                let before = &symbol.signature[..at];
                let start = before
                    .rfind(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                    .map_or(0, |at| at + 1);
                return &before[start..];
            }
            let module = self.julia_module_of(symbol.file, Some(method));
            module
                .and_then(|module| modules.imported.get(&(module, name)).copied())
                .unwrap_or(named(module))
        };
        let homes: Vec<&str> = methods.iter().map(|&method| home(method)).collect();
        if homes.iter().all(|home| *home == homes[0]) {
            return;
        }
        let wanted: Vec<&str> = match reference.qualifier.as_deref() {
            Some(qualifier) => vec![qualifier.rsplit('.').next().unwrap_or(qualifier)],
            None => {
                let scope = reference
                    .scope
                    .map(|scope| self.base[file as usize] + scope);
                match self.julia_module_of(file, scope) {
                    Some(module) => vec![
                        modules
                            .imported
                            .get(&(module, name))
                            .copied()
                            .unwrap_or(named(Some(module))),
                    ],
                    // A test file sees what the file that includes it uses.
                    None => {
                        let mut used: Vec<&str> =
                            imports.names.keys().map(String::as_str).collect();
                        let mut current = file;
                        for _ in 0..modules.including.len() {
                            let Some(&(above, _)) = modules.including.get(&current) else {
                                break;
                            };
                            used.extend(
                                self.file_imports[above as usize]
                                    .names
                                    .keys()
                                    .map(String::as_str),
                            );
                            current = above;
                        }
                        used
                    }
                }
            }
        };
        if homes.iter().any(|home| wanted.contains(home)) {
            let mut kept = homes.iter().map(|home| wanted.contains(home));
            methods.retain(|_| kept.next().unwrap_or(true));
        }
    }

    /// Whether a function is declared inside another one.
    fn julia_local(&self, symbol: u32) -> bool {
        if symbol as usize >= self.symbols.len() {
            return false;
        }
        let parent = self.symbols[symbol as usize].parent;
        parent != NONE && self.symbols[parent as usize].kind.is_callable()
    }

    /// Every method and type `name` of the package of the file and of the packages it uses.
    pub(super) fn julia_candidates(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
        modules: Option<&[u32]>,
    ) -> Ids {
        let package = |file: u32| package(&self.input.files[file as usize].path);
        let packages: smallvec::SmallVec<[&str; 4]> = match modules {
            Some(modules) => modules
                .iter()
                .map(|&module| package(self.symbols[module as usize].file))
                .collect(),
            None => std::iter::once(file)
                .chain(imports.files.iter().map(|&(_, target)| target))
                .map(package)
                .collect(),
        };
        let included =
            |other: u32| other == file || imports.files.iter().any(|&(_, target)| target == other);
        let all: Ids = self
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&candidate| {
                let symbol = &self.symbols[candidate as usize];
                self.file_type(symbol.file) == Some(FileType::Julia)
                    && (symbol.kind.is_callable() || symbol.kind.is_type())
                    && symbol.kind != SymKind::Macro
                    && !self.julia_local(candidate)
                    && packages.contains(&package(symbol.file))
                    && (included(symbol.file) || !self.is_test(candidate))
                    // A method in a type is a constructor of it.
                    && (symbol.kind != SymKind::Method
                        || self.symbols[symbol.parent as usize].name == symbol.name)
            })
            .collect();
        // What a test file defines hides the function of the package.
        let own: Ids = all
            .iter()
            .copied()
            .filter(|&candidate| {
                self.is_test(candidate) && included(self.symbols[candidate as usize].file)
            })
            .collect();
        if own.is_empty() || modules.is_some() {
            all
        } else {
            own
        }
    }

    fn julia_argument<'t>(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        form: &'t str,
    ) -> Kind<'t>
    where
        'a: 't,
    {
        if let Some(name) = form.strip_prefix('=') {
            return match self.julia_nominal_type(file, imports, reference.scope, name) {
                Some(symbol) => Kind::Project(symbol),
                None if builtin(name).is_some() => Kind::Builtin(name),
                None => Kind::Unknown,
            };
        }
        let Some(name) = form.strip_prefix('@') else {
            return Kind::Unknown;
        };
        if let Some(binding) =
            self.binding(file, reference.scope, name, reference.line, reference.byte)
        {
            let written = head(&binding.type_name);
            // `o::Ord` of `where {Ord<:Ordering}` is an `Ordering`.
            let head = reference
                .scope
                .and_then(|scope| {
                    self.symbols
                        .get((self.base[file as usize] + scope) as usize)
                })
                .and_then(|symbol| {
                    variables(symbol.signature.as_str())
                        .into_iter()
                        .find(|(variable, _)| *variable == written)?
                        .1
                })
                .unwrap_or(written);
            let (head, declared) = match of_base(head) {
                Some(last) => (last, None),
                None => (
                    head,
                    self.julia_nominal_type(file, imports, reference.scope, head),
                ),
            };
            return match declared {
                Some(symbol)
                    if matches!(
                        self.symbols[symbol as usize].kind,
                        SymKind::Struct | SymKind::Iface
                    ) =>
                {
                    Kind::Project(symbol)
                }
                Some(_) => Kind::Unknown,
                None if builtin(head).is_some() => Kind::Builtin(head),
                None => Kind::Unknown,
            };
        }
        // The orders of `Base.Order`.
        if matches!(name, "Forward" | "Reverse") && !self.by_name.contains_key(name) {
            return Kind::Builtin(if name == "Forward" {
                "ForwardOrdering"
            } else {
                "ReverseOrdering"
            });
        }
        // `load(Row, path)` passes the type itself.
        let is_type = name.starts_with(char::is_uppercase)
            && (builtin(name).is_some()
                || self
                    .julia_nominal_type(file, imports, reference.scope, name)
                    .is_some());
        if is_type {
            Kind::Builtin("Type")
        } else {
            Kind::Unknown
        }
    }

    /// What the only constant of this name in the package stands for.
    fn julia_constant(&self, file: u32, name: &str) -> Option<&'static str> {
        let own = package(&self.input.files[file as usize].path);
        let mut constants = self.by_name.get(name)?.iter().filter_map(|&symbol| {
            let symbol = &self.symbols[symbol as usize];
            (symbol.kind == SymKind::Const
                && self.file_type(symbol.file) == Some(FileType::Julia)
                && package(&self.input.files[symbol.file as usize].path) == own)
                .then(|| symbol.signature.as_str())
        });
        let signature = constants.next().filter(|_| constants.next().is_none())?;
        let (_, value) = signature.split_once('=')?;
        Some(value.split('#').next().unwrap_or(value).trim())
    }

    /// The types that a parameter takes: several for `Union{Row, Bin}` and for
    /// `const Any2 = Union{Row, Bin}`.
    fn julia_kinds<'t>(
        &self,
        file: u32,
        method: u32,
        parameter: &Parameter<'t>,
        depth: usize,
        found: &mut Vec<Kind<'t>>,
    ) {
        let single = self.julia_kind(file, method, parameter.kind);
        let union = if single != Kind::Unknown || depth > 3 {
            None
        } else if parameter.kind == Some("Union") {
            Some(parameter.written)
        } else {
            parameter
                .kind
                .and_then(|name| self.julia_constant(file, name))
                .filter(|value| value.starts_with("Union{"))
        };
        let Some(parts) = union.and_then(curly_of).filter(|parts| !parts.is_empty()) else {
            found.push(single);
            return;
        };
        for written in parts {
            let part = Parameter {
                kind: Some(head(written)).filter(|kind| is_julia_nominal_type(kind)),
                written,
                ..*parameter
            };
            self.julia_kinds(file, method, &part, depth + 1, found);
        }
    }

    /// Whether two type parameters are the same type; nothing if the text does not tell.
    fn julia_same_type(&self, file: u32, method: u32, one: &str, two: &str) -> Option<bool> {
        if one == two {
            return Some(true);
        }
        let kind = |text: &str| {
            let name = head(text);
            let name = self.julia_constant(file, name).map_or(name, head);
            match self.julia_kind(file, method, Some(name)) {
                Kind::Builtin(name) => Kind::Builtin(builtin_name(name)),
                Kind::Project(symbol) => Kind::Project(symbol),
                Kind::Unknown => Kind::Unknown,
            }
        };
        (self.julia_passes(kind(one), kind(two)) == Some(false)).then_some(false)
    }

    /// The type of a parameter, read in the file of the method.
    fn julia_kind<'t>(&self, file: u32, method: u32, kind: Option<&'t str>) -> Kind<'t> {
        let Some(name) = kind else {
            return Kind::Unknown;
        };
        if let Some(name) = of_base(name) {
            return if builtin(name).is_some() {
                Kind::Builtin(name)
            } else {
                Kind::Unknown
            };
        }
        let imports = &self.file_imports[file as usize];
        let scope = Some(method - self.base[file as usize]);
        match self.julia_nominal_type(file, imports, scope, name) {
            Some(symbol)
                if matches!(
                    self.symbols[symbol as usize].kind,
                    SymKind::Struct | SymKind::Iface
                ) =>
            {
                Kind::Project(symbol)
            }
            Some(_) => Kind::Unknown,
            None if builtin(name).is_some() => Kind::Builtin(name),
            None => Kind::Unknown,
        }
    }

    /// The type outside of the project that a type of it stands below, `Any` without one; nothing
    /// if the signature does not show it.
    fn julia_base(&self, symbol: u32) -> Option<&str> {
        let mut last = symbol;
        for _ in 0..CHAIN {
            match self.supertypes.get(&last).and_then(|above| above.first()) {
                Some(&above) => last = above,
                None => break,
            }
        }
        let signature = self.symbols.get(last as usize)?.signature.as_str();
        // `struct Row{T<:Real} <: AbstractDict{T, Int}`
        let mut depth = 0usize;
        for (at, ch) in signature.char_indices() {
            match ch {
                '{' | '(' => depth += 1,
                '}' | ')' => depth = depth.saturating_sub(1),
                '…' => return None,
                '<' if depth == 0 && signature[at..].starts_with("<:") => {
                    let base = head(&signature[at + 2..]);
                    let base = base.split_whitespace().next()?;
                    return Some(of_base(base).unwrap_or(base));
                }
                _ => {}
            }
        }
        Some("Any")
    }

    /// Whether a value of type `given` goes to a parameter of type `wanted`; nothing if open.
    fn julia_passes(&self, given: Kind, wanted: Kind) -> Option<bool> {
        match (given, wanted) {
            (Kind::Builtin(given), Kind::Builtin(wanted)) => builtin_passes(given, wanted),
            // A value declared as `AbstractDict` may be of a type of the package below it.
            (Kind::Builtin(given), Kind::Project(_)) if !is_open(given) => Some(false),
            (Kind::Builtin(given), Kind::Project(wanted)) => match self.julia_base(wanted)? {
                "Any" => Some(false),
                base => builtin_passes(base, given).filter(|passes| !passes),
            },
            (Kind::Project(given), Kind::Project(wanted)) => {
                // A declared interface may hold any type below it.
                (self.julia_subtype_of(given, wanted))
                    .then_some(true)
                    .or_else(|| (!self.julia_subtype_of(wanted, given)).then_some(false))
            }
            (Kind::Project(_), Kind::Builtin(wanted)) if !is_open(wanted) => Some(false),
            (Kind::Project(given), Kind::Builtin(wanted)) => match self.julia_base(given)? {
                "Any" => Some(false),
                base => builtin_passes(base, wanted),
            },
            (Kind::Unknown, _) | (_, Kind::Unknown) => None,
        }
    }

    /// The one method whose parameters take what every other one takes: `nv(g::AbstractGraph)`.
    fn julia_general(&self, methods: &[u32], arguments: usize) -> Option<u32> {
        let shown: Vec<Method> = methods
            .iter()
            .map(|&symbol| {
                let symbol = &self.symbols[symbol as usize];
                method(&symbol.signature, &symbol.name).filter(|method| method.whole)
            })
            .collect::<Option<_>>()?;
        let kinds: Vec<Vec<Option<Kind>>> = shown
            .iter()
            .zip(methods)
            .map(|(shown, &symbol)| {
                (0..arguments)
                    .map(|position| {
                        let kind = shown.at(position)?.kind.filter(|kind| *kind != "Any")?;
                        let file = self.symbols[symbol as usize].file;
                        Some(self.julia_kind(file, symbol, Some(kind)))
                    })
                    .collect()
            })
            .collect();
        let mut general = (0..methods.len()).filter(|&at| {
            (0..methods.len()).all(|other| {
                (0..arguments).all(
                    |position| match (kinds[at][position], kinds[other][position]) {
                        (None, _) => true,
                        (Some(_), None) => false,
                        (Some(wide), Some(narrow)) => {
                            wide == narrow && wide != Kind::Unknown
                                || self.julia_passes(narrow, wide) == Some(true)
                        }
                    },
                )
            })
        });
        let first = general.next()?;
        general.next().is_none().then(|| methods[first])
    }

    /// Whether `stricter` runs instead of `other`: each parameter is at least as narrow, one is
    /// narrower, and the argument there is known.
    fn julia_stricter(
        &self,
        (stricter_symbol, stricter): (u32, &Method),
        (other_symbol, other): (u32, &Method),
        arguments: &[Kind],
        curly: &[Option<String>],
    ) -> bool {
        if !stricter.whole || !other.whole {
            return false;
        }
        let mut narrower = false;
        // `Heap{T, Forward}()` runs instead of `Heap{T, O}()`.
        for (set, (first, second)) in curly.iter().zip(stricter.curly.iter().zip(&other.curly)) {
            match (set, first, second) {
                (Some(set), Some(first), None) if set == first => narrower = true,
                (_, None, None) => {}
                _ if first == second => {}
                _ => return false,
            }
        }
        for (position, &argument) in arguments.iter().enumerate() {
            let (Some(first), Some(second)) = (stricter.at(position), other.at(position)) else {
                return false;
            };
            if first.kind == second.kind {
                narrower |= second.variadic && !first.variadic;
                continue;
            }
            let limited = first.limited;
            let first = self.julia_kind(
                self.symbols[stricter_symbol as usize].file,
                stricter_symbol,
                first.kind,
            );
            if limited || self.julia_passes(argument, first) != Some(true) {
                return false;
            }
            let below = second.kind.is_none_or(|name| name == "Any")
                || self.julia_passes(
                    first,
                    self.julia_kind(
                        self.symbols[other_symbol as usize].file,
                        other_symbol,
                        second.kind,
                    ),
                ) == Some(true);
            if !below {
                return false;
            }
            narrower = true;
        }
        narrower
    }
}

fn targets_of(symbols: &[u32], confidence: Confidence) -> Outcome {
    Outcome::Targets(
        symbols.iter().map(|&symbol| (symbol, confidence)).collect(),
        confidence,
    )
}

impl<'t> Method<'t> {
    fn at(&self, position: usize) -> Option<Parameter<'t>> {
        self.parameters
            .get(position)
            .or_else(|| self.parameters.last().filter(|last| last.variadic))
            .copied()
    }
}

fn takes(method: &Method, arity: u8) -> bool {
    if arity == facts::NO_ARITY {
        return true;
    }
    let arity = usize::from(arity);
    let required = method
        .parameters
        .iter()
        .filter(|parameter| !parameter.optional && !parameter.variadic)
        .count();
    let variadic = method.parameters.last().is_some_and(|last| last.variadic);
    arity >= required && (variadic || arity <= method.parameters.len())
}

/// The folder of the package that holds a file: the one above `src`, `test`, `docs` and the like.
fn package(path: &str) -> &str {
    for (at, _) in path.match_indices('/').chain([(0, "")]) {
        let rest = &path[at..];
        let folder = rest.trim_start_matches('/').split('/').next();
        if at + 1 < path.len()
            && rest.trim_start_matches('/').contains('/')
            && matches!(
                folder,
                Some("src" | "test" | "benchmark" | "bench" | "docs" | "examples" | "perf")
            )
        {
            return &path[..at];
        }
    }
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn builtin(name: &str) -> Option<&'static [&'static str]> {
    BUILTIN
        .iter()
        .find(|(known, _)| *known == name)
        .map(|&(_, above)| above)
}

/// `Ordering` of `Base.Ordering` and `Base.Order.Ordering`.
fn of_base(name: &str) -> Option<&str> {
    let (module, last) = name.rsplit_once('.')?;
    (module.split('.').next() == Some(JULIA_BASE_MODULE)).then_some(last)
}

/// `Pair` of `Pair{K, V}`.
fn head(name: &str) -> &str {
    name.split('{').next().unwrap_or(name).trim()
}

/// How many parameters `const MinHeap{T} = ..` gives its own name.
fn own_parameters(signature: &str) -> usize {
    signature
        .split_once('=')
        .and_then(|(name, _)| curly_of(name))
        .map_or(0, |parameters| parameters.len())
}

/// `T` and `Forward` of `Heap{T, Forward}`; nothing without brackets.
fn curly_of(written: &str) -> Option<Vec<&str>> {
    let open = written.find('{')?;
    let end = open + closing(&written[open..])?;
    let parts = split(&written[open + 1..end - 1])?;
    Some(parts.into_iter().map(str::trim).collect())
}

/// The name of a built-in type as the table writes it.
fn builtin_name(name: &str) -> &'static str {
    BUILTIN
        .iter()
        .find(|(known, _)| *known == name)
        .map_or("", |(known, _)| known)
}

/// `inc!(ct::Accumulator{T, V}, x, n = 1) where {T, V} = …`, `function Stack{T}(xs...) where T`.
fn method<'t>(signature: &'t str, name: &str) -> Option<Method<'t>> {
    let start = signature.match_indices(name).find_map(|(at, _)| {
        let before = signature[..at].chars().next_back();
        let behind = signature[at + name.len()..].chars().next();
        (!before.is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
            && matches!(behind, Some('(' | '{')))
        .then_some(at + name.len())
    })?;
    let mut rest = &signature[start..];
    let mut curly = Vec::new();
    if rest.starts_with('{') {
        curly = curly_of(rest)?;
        rest = &rest[closing(rest)?..];
    }
    let end = closing(rest.starts_with('(').then_some(rest)?)?;
    let (list, behind) = (&rest[1..end - 1], &rest[end..]);
    let variables = variables(behind);
    let curly = curly.into_iter().map(|text| {
        let free = variables.iter().any(|(variable, _)| *variable == text);
        (!free).then_some(text)
    });
    let curly = curly.collect();
    let mut parameters = Vec::new();
    for part in split(list)? {
        let (part, default) = match part.split_once('=') {
            Some((part, _)) => (part, true),
            None => (part, false),
        };
        let part = part.trim();
        let (part, variadic) = match part.strip_suffix("...") {
            Some(part) => (part, true),
            None => (part, false),
        };
        let written = part.rsplit_once("::").map(|(_, kind)| kind.trim());
        let kind = written.map(head);
        // `Row{K, V}` takes every `Row` where `K` and `V` are free.
        let limited = written.is_some_and(|written| {
            let Some(open) = written.find('{') else {
                return false;
            };
            let inside = written[open + 1..].strip_suffix('}').unwrap_or_default();
            let parts = split(inside).unwrap_or_default();
            parts.is_empty()
                || parts.iter().any(|part| {
                    !variables.iter().any(|(variable, bound)| {
                        *variable == part.trim()
                            && (bound.is_none() || builtin(head(written)).is_none())
                    })
                })
        });
        let kind = match variables
            .iter()
            .find(|(variable, _)| Some(*variable) == kind)
        {
            Some(&(_, bound)) => bound,
            None => kind,
        };
        parameters.push(Parameter {
            kind: kind.filter(|kind| is_julia_nominal_type(kind)),
            written: written.unwrap_or_default(),
            limited,
            optional: default,
            variadic,
        });
    }
    Some(Method {
        curly,
        parameters,
        whole: signature.len() < 140,
    })
}

/// The type variables of `where {K, V<:Number}` with the type they stay below.
fn variables(behind: &str) -> Vec<(&str, Option<&str>)> {
    let mut found = Vec::new();
    for (at, word) in behind.match_indices("where ") {
        let rest = behind[at + word.len()..].trim_start();
        let list = match closing(rest) {
            Some(end) if rest.starts_with('{') => &rest[1..end - 1],
            _ => rest.split([' ', '=']).next().unwrap_or_default(),
        };
        for part in split(list).unwrap_or_default() {
            let (name, bound) = match part.split_once("<:") {
                Some((name, bound)) => (name, Some(head(bound))),
                None => (part, None),
            };
            found.push((name.trim(), bound));
        }
    }
    found
}

/// The positional parameters, up to `;`.
fn split(list: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let (mut from, mut at) = (0, 0);
    while let Some(ch) = list[at..].chars().next() {
        match ch {
            '(' | '{' | '[' => {
                at += closing(&list[at..])?;
                continue;
            }
            '…' => return None,
            ',' => {
                parts.push(&list[from..at]);
                from = at + 1;
            }
            ';' => break,
            _ => {}
        }
        at += ch.len_utf8();
    }
    parts.push(&list[from..at]);
    parts.retain(|part| !part.trim().is_empty());
    Some(parts)
}

/// The place behind the bracket that closes the first one.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, ch) in text.char_indices() {
        match ch {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_types_decide_only_what_the_table_says() {
        for (name, above) in BUILTIN {
            for other in above {
                assert!(builtin(other).is_some(), "{other} above {name} has no row");
            }
        }
        for (given, wanted, expected) in [
            ("AbstractUnitRange", "AbstractVector", Some(true)),
            ("Signed", "Integer", Some(true)),
            ("Integer", "Int64", None),
            ("Integer", "String", Some(false)),
            ("Array", "AbstractVector", None),
            ("DenseArray", "AbstractVector", None),
            ("AbstractRange", "DenseVector", Some(false)),
            ("Real", "AbstractVector", Some(false)),
            ("StridedArray", "AbstractVector", None),
            ("Int64", "StridedArray", None),
        ] {
            assert_eq!(
                builtin_passes(given, wanted),
                expected,
                "{given} to {wanted}"
            );
        }
    }

    #[test]
    fn signatures_name_their_parameter_types() {
        for (signature, name, curly, expected) in [
            (
                "inc!(ct::Accumulator{T, V}, x, n::Int = 1) where {T, V} = inc!(ct, x)",
                "inc!",
                0,
                &["Accumulator", "-", "Int?"][..],
            ),
            (
                "function Stack{T}(xs::V...; by = f) where {T, V<:Number}",
                "Stack",
                1,
                &["Number*"],
            ),
            ("Row() = Row(1)", "Row", 0, &[]),
            ("f(::Type{T}, (a, b)) where T", "f", 0, &["Type", "-"]),
        ] {
            let method = method(signature, name);
            let shown: Option<Vec<String>> = method.as_ref().map(|method| {
                method
                    .parameters
                    .iter()
                    .map(|parameter| {
                        let mark = match (parameter.optional, parameter.variadic) {
                            (true, _) => "?",
                            (_, true) => "*",
                            _ => "",
                        };
                        format!("{}{mark}", parameter.kind.unwrap_or("-"))
                    })
                    .collect()
            });
            assert_eq!(
                shown.as_deref(),
                Some(
                    &expected
                        .iter()
                        .map(|text| (*text).to_owned())
                        .collect::<Vec<_>>()[..]
                ),
                "{signature}"
            );
            assert_eq!(
                method.map(|method| method.curly.len()),
                Some(curly),
                "{signature}"
            );
        }
        assert_eq!(package("src/a.jl"), "");
        assert_eq!(package("lib/Core/src/x/a.jl"), "lib/Core");
        assert_eq!(package("lib/Core/test/a.jl"), "lib/Core");
        assert_eq!(package("tools/a.jl"), "tools");
    }
}
