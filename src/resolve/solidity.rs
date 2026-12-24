//! The function that a Solidity call runs. `rows[id].add(1)` is followed from type to type through
//! structs, mappings, `using X for Y` and the linear order of the base contracts, and of several
//! overloads the one whose parameters take the arguments is called
//! (`src/extract/solidity_types.rs` reads the declarations).

use super::*;

/// More overloads than an answer names.
const OVERLOADS: usize = 4;
/// Nested expressions and types; longer chains are a cycle.
const DEPTH: usize = 40;
/// Bases above each other.
const BASES: usize = 200;

/// The declarations of all Solidity files.
#[derive(Default)]
pub(super) struct Solidity<'a> {
    files: HashMap<u32, Source<'a>>,
    contracts: Vec<Contract<'a>>,
    types: Vec<Declared<'a>>,
    functions: Vec<Function<'a>>,
    /// `using .. global` per type.
    everywhere: HashMap<Owner, Vec<Using<'a>>>,
    /// The files that declare or import a name at file level.
    declaring: HashMap<&'a str, Vec<u32>>,
}

#[derive(Default)]
struct Source<'a> {
    /// Per name here the file and the name there; `*` stands for the file itself.
    imports: HashMap<&'a str, Vec<(u32, &'a str)>>,
    /// Files whose names are all visible, and the files that those see in the same way.
    whole: Vec<u32>,
    reach: std::sync::OnceLock<HashSet<u32>>,
    names: Names<'a>,
}

/// What a file or a contract declares.
#[derive(Default)]
struct Names<'a> {
    contracts: HashMap<&'a str, usize>,
    types: HashMap<&'a str, usize>,
    values: HashMap<&'a str, Value<'a>>,
    functions: HashMap<&'a str, Vec<usize>>,
    using: Vec<Using<'a>>,
}

#[derive(Clone, Copy)]
struct Value<'a> {
    symbol: Option<u32>,
    visibility: &'a str,
    type_name: &'a str,
    home: Home,
}

#[derive(Clone)]
struct Using<'a> {
    /// `Library` or `{one,Library.two`
    what: &'a str,
    target: &'a str,
    home: Home,
    global: bool,
}

struct Contract<'a> {
    symbol: Option<u32>,
    file: u32,
    parents: Vec<&'a str>,
    names: Names<'a>,
    /// The contract, then its bases from the most derived one on; whether all of them are known.
    order: (Vec<usize>, bool),
}

struct Declared<'a> {
    symbol: Option<u32>,
    kind: Kind,
    home: Home,
    /// Fields of a structure; the type under a user-defined type has no name.
    fields: Vec<(&'a str, &'a str)>,
    /// The values of an enumeration.
    values: Vec<(&'a str, Option<u32>)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Struct,
    Enum,
    Named,
}

struct Function<'a> {
    symbol: Option<u32>,
    kind: &'a str,
    home: Home,
    parameters: Vec<(&'a str, &'a str)>,
    results: Vec<&'a str>,
    visibility: &'a str,
    /// Whether it is more than the head of an interface or abstract contract.
    written: bool,
}

/// A contract (`true`) or another declared type.
type Owner = (bool, usize);

/// From where a member of a contract is named.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    /// `load()`
    Inside,
    /// `super.load()`
    Above,
    /// `Library.load()`
    Named,
    /// `token.load()`
    Outside,
}

/// Where a type or name is written: the file and the contract.
type Home = (u32, Option<usize>);

#[derive(Clone, Debug, PartialEq)]
enum Type {
    Basic(String),
    Contract(usize),
    Declared(usize),
    Array(Box<Type>, String),
    /// The type of the key, if known, and of the value.
    Mapping(Option<Box<Type>>, Box<Type>),
    Tuple(Vec<Option<Type>>),
    /// A number: negative, its bits, and the bytes that a hexadecimal one is written with.
    Number(bool, Option<u32>, Option<u32>),
    /// Text or bytes written in the source, with the length.
    Text(u32),
    /// The type itself: `Row` in `Row(1)`.
    Name(Box<Type>),
    /// `type(uint256)`
    Meta(Box<Type>),
    File(u32),
    /// `super` of a contract.
    Super(usize),
    /// Functions of one name, with the value in front of an extension function, and whether no
    /// unknown base can hide them.
    Functions(Vec<usize>, Option<Box<Type>>, bool),
    /// A variable, constant or enumeration value named through its owner: `Limits.MAX`, or a
    /// getter: `token.owner`.
    Getter(Option<u32>, Box<Type>),
    /// A function or value of the language: `msg`, `abi`, `x.push`.
    Builtin(&'static str),
}

fn basic(name: &str) -> Type {
    Type::Basic(name.to_owned())
}

/// The parts of `(op part ..)`.
fn parts(text: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b' ' if depth == 0 => {
                parts.push(&text[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
}

fn list(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(';').collect()
    }
}

/// The key and the value of `mapping<key=>value>`.
fn mapping(text: &str) -> Option<(&str, &str)> {
    let inside = text.strip_prefix("mapping<")?.strip_suffix('>')?;
    // A key is never a mapping.
    inside.split_once("=>")
}

impl<'a> Index<'a> {
    fn solidity(&self) -> &Solidity<'a> {
        self.solidity.get_or_init(|| {
            let mut solidity = Solidity::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) == Some(FileType::Solidity)
                    && let Some(declarations) = self.facts(file).and_then(|facts| {
                        facts.source_identity(SourceIdentityKind::SolidityDeclarations, 0)
                    })
                {
                    self.read_solidity(file, declarations, &mut solidity);
                }
            }
            solidity.finish();
            solidity
        })
    }

    fn read_solidity(&self, file: u32, declarations: &'a str, solidity: &mut Solidity<'a>) {
        let mut source = Source::default();
        // Contracts first: a member line can only name one of this file.
        for line in declarations.lines() {
            let mut fields = line.split('\t');
            if fields.next() != Some("C") {
                continue;
            }
            let [name, line, parents] = std::array::from_fn(|_| fields.next().unwrap_or_default());
            source
                .names
                .contracts
                .insert(name, solidity.contracts.len());
            solidity.contracts.push(Contract {
                symbol: self.solidity_symbol(file, line, name),
                file,
                parents: list(parents),
                names: Names::default(),
                order: (Vec::new(), false),
            });
        }
        let own = |source: &Source<'a>, name: &str| source.names.contracts.get(name).copied();
        for line in declarations.lines() {
            let mut fields = line.split('\t');
            let mark = fields.next().unwrap_or_default();
            let [owner, name, third, fourth, fifth, sixth, seventh, eighth] =
                std::array::from_fn(|_| fields.next().unwrap_or_default());
            if mark == "C" {
                continue;
            }
            if mark == "I" {
                let Some(target) = self.solidity_file(file, owner) else {
                    continue;
                };
                if name == "*" {
                    source.whole.push(target);
                } else {
                    for pair in name.split(',') {
                        if let Some((here, there)) = pair.split_once('=') {
                            source
                                .imports
                                .entry(here)
                                .or_default()
                                .push((target, there));
                        }
                    }
                }
                continue;
            }
            if mark == "F" {
                let (owner, structure) = owner.split_once('.').unwrap_or(("", owner));
                let names = match own(&source, owner) {
                    Some(at) => &solidity.contracts[at].names,
                    None => &source.names,
                };
                if let Some(&at) = names.types.get(structure) {
                    solidity.types[at].fields.push((name, third));
                }
                continue;
            }
            let contract = own(&source, owner);
            let home = (file, contract);
            let symbol = self.solidity_symbol(file, third, name);
            let names = match contract {
                Some(at) => &mut solidity.contracts[at].names,
                None => &mut source.names,
            };
            match mark {
                "S" | "E" | "T" => {
                    names.types.insert(name, solidity.types.len());
                    solidity.types.push(Declared {
                        symbol,
                        kind: match mark {
                            "S" => Kind::Struct,
                            "E" => Kind::Enum,
                            _ => Kind::Named,
                        },
                        home,
                        fields: if mark == "T" {
                            vec![("", fourth)]
                        } else {
                            Vec::new()
                        },
                        values: list(if mark == "E" { fourth } else { "" })
                            .into_iter()
                            .filter_map(|value| value.split_once(':'))
                            .map(|(value, line)| (value, self.solidity_symbol(file, line, value)))
                            .collect(),
                    });
                }
                "V" => {
                    names.values.insert(
                        name,
                        Value {
                            symbol,
                            visibility: fifth,
                            type_name: fourth,
                            home,
                        },
                    );
                }
                "M" => {
                    names
                        .functions
                        .entry(name)
                        .or_default()
                        .push(solidity.functions.len());
                    solidity.functions.push(Function {
                        symbol,
                        kind: fourth,
                        home,
                        parameters: list(fifth)
                            .into_iter()
                            .map(|parameter| parameter.split_once(' ').unwrap_or((parameter, "")))
                            .collect(),
                        results: list(sixth),
                        written: !seventh.is_empty(),
                        visibility: eighth,
                    });
                }
                "U" => names.using.push(Using {
                    what: name,
                    target: third,
                    home,
                    global: fourth == "global",
                }),
                _ => {}
            }
        }
        solidity.files.insert(file, source);
    }

    fn solidity_symbol(&self, file: u32, line: &str, name: &str) -> Option<u32> {
        let line: u32 = line.parse().ok()?;
        let symbols = &self.facts(file)?.symbols;
        let from = symbols.partition_point(|symbol| symbol.line < line);
        symbols[from..]
            .iter()
            .take_while(|symbol| symbol.line == line)
            .position(|symbol| &*symbol.name == name)
            .map(|at| self.base[file as usize] + (from + at) as u32)
    }

    /// The function, event, error, modifier or contract that a use names, as far as the
    /// declarations tell it.
    pub(super) fn solidity_use(&self, file: u32, reference: &Ref, line: &str) -> Option<Outcome> {
        let known = self.solidity_target(file, line);
        // The bare name of a member says nothing without its owner.
        let member = reference.qualifier.is_none()
            && line
                .split('\t')
                .nth(2)
                .is_some_and(|callee| callee.starts_with("(. "));
        known.or_else(|| member.then_some(Outcome::External))
    }

    fn solidity_target(&self, file: u32, line: &str) -> Option<Outcome> {
        let mut fields = line.split('\t');
        let contract = fields.next().unwrap_or_default();
        let mode = fields.next().unwrap_or_default();
        let callee = fields.next().unwrap_or_default();
        let solidity = self.solidity();
        let source = solidity.files.get(&file)?;
        let home = (file, source.names.contracts.get(contract).copied());
        let stated = |symbol: Option<u32>, confidence: Confidence| {
            symbol.map(|symbol| {
                Outcome::Targets(smallvec::smallvec![(symbol, confidence)], confidence)
            })
        };
        let exact = |symbol: Option<u32>| stated(symbol, Confidence::Exact);
        // A variable of the function that holds one.
        if callee.starts_with(':') {
            return Some(Outcome::External);
        }
        if mode == "n" {
            let Type::Contract(created) = solidity.read_type(home, callee, 0)? else {
                return None;
            };
            return exact(solidity.contracts[created].symbol);
        }
        let named: Vec<(Option<&str>, Option<Type>)> = fields
            .map(|argument| match argument.split_once('=') {
                Some((name, value)) if !name.is_empty() && is_identifier(name) => {
                    (Some(name), solidity.value(home, value, 0))
                }
                _ => (None, solidity.value(home, argument, 0)),
            })
            .collect();
        let found = if mode == "m" && !callee.starts_with('(') {
            solidity.modifier(home, callee)
        } else {
            solidity.value(home, callee, 0)
        }?;
        match found {
            Type::Functions(functions, bound, sure) => {
                let wanted: Vec<usize> = functions
                    .into_iter()
                    .filter(|&at| {
                        let kind = solidity.functions[at].kind;
                        match mode {
                            "e" => matches!(kind, "event" | "error"),
                            "m" => kind == "modifier",
                            _ => kind != "modifier",
                        }
                    })
                    .collect();
                if mode == "v" {
                    return match wanted.as_slice() {
                        [only] => stated(solidity.functions[*only].symbol, confidence_of(sure)),
                        _ => None,
                    };
                }
                solidity.chosen(&wanted, bound.as_deref(), &named, sure)
            }
            Type::Getter(symbol, _) => exact(symbol),
            // A type in front of a dot is no value; the other rules know the variables.
            Type::Name(_) if mode == "v" => Some(Outcome::External),
            Type::Name(inner) => match *inner {
                Type::Contract(at) => exact(solidity.contracts[at].symbol),
                Type::Declared(at) => exact(solidity.types[at].symbol),
                _ => Some(Outcome::External),
            },
            Type::Builtin(_) => Some(Outcome::External),
            _ if mode == "v" => None,
            _ => Some(Outcome::External),
        }
    }
}

impl<'a> Solidity<'a> {
    /// What needs all declarations: the order of the bases, names per file, global directives.
    fn finish(&mut self) {
        for (&file, source) in &self.files {
            let names = &source.names;
            for name in names
                .contracts
                .keys()
                .chain(names.types.keys())
                .chain(names.values.keys())
                .chain(names.functions.keys())
                .chain(source.imports.keys())
            {
                self.declaring.entry(name).or_default().push(file);
            }
        }
        for files in self.declaring.values_mut() {
            files.sort_unstable();
            files.dedup();
        }
        let bases: Vec<(Vec<usize>, bool)> = self
            .contracts
            .iter()
            .enumerate()
            .map(|(at, contract)| {
                let mut known = true;
                let mut parents = Vec::new();
                // The last base comes first.
                for parent in contract.parents.iter().rev() {
                    match self.base_named(contract.file, parent) {
                        Some(parent) if parent != at => parents.push(parent),
                        _ => known = false,
                    }
                }
                (parents, known)
            })
            .collect();
        let mut orders: Vec<Option<(Vec<usize>, bool)>> = vec![None; bases.len()];
        let mut open = vec![false; bases.len()];
        for at in 0..bases.len() {
            order_of(at, &bases, &mut orders, &mut open, 0);
        }
        for (contract, order) in self.contracts.iter_mut().zip(orders) {
            contract.order = order.unwrap_or_default();
        }
        let mut everywhere: HashMap<Owner, Vec<Using<'a>>> = HashMap::default();
        let mut files: Vec<u32> = self.files.keys().copied().collect();
        files.sort_unstable();
        for file in files {
            for using in &self.files[&file].names.using {
                if using.global
                    && let Some(owner) = self
                        .read_type(using.home, using.target, 0)
                        .as_ref()
                        .and_then(owner_of)
                {
                    everywhere.entry(owner).or_default().push(using.clone());
                }
            }
        }
        self.everywhere = everywhere;
    }

    /// A contract and its bases in the order in which a name is looked up (C3, the last base
    /// first), and whether every base is known.
    fn order(&self, contract: usize) -> (&[usize], bool) {
        let (order, known) = &self.contracts[contract].order;
        (order, *known)
    }

    /// A base is a contract of this file or an imported one, maybe behind the name of a file.
    fn base_named(&self, file: u32, text: &str) -> Option<usize> {
        let mut path = text.split('.');
        let mut found = self.file_type(file, path.next()?, 0)?;
        for part in path {
            let Type::File(file) = found else {
                return None;
            };
            found = self.file_type(file, part, 0)?;
        }
        match found {
            Type::Name(inner) => match *inner {
                Type::Contract(contract) => Some(contract),
                _ => None,
            },
            _ => None,
        }
    }

    /// The type that a declaration writes.
    fn read_type(&self, home: Home, text: &str, depth: usize) -> Option<Type> {
        if depth > DEPTH || text.is_empty() || text == "?" {
            return None;
        }
        if let Some((key, value)) = mapping(text) {
            return Some(Type::Mapping(
                self.read_type(home, key, depth + 1).map(Box::new),
                Box::new(self.read_type(home, value, depth + 1)?),
            ));
        }
        if let Some((element, size)) = text
            .strip_suffix(']')
            .and_then(|array| array.rsplit_once('['))
        {
            return Some(Type::Array(
                Box::new(self.read_type(home, element, depth + 1)?),
                size.to_owned(),
            ));
        }
        if is_basic(text) {
            return Some(basic(text));
        }
        let mut path = text.split('.');
        let first = path.next()?;
        let mut found = home
            .1
            .and_then(|contract| self.contract_type(contract, first))
            .or_else(|| self.file_type(home.0, first, 0))?;
        for part in path {
            found = match found {
                Type::File(file) => self.file_type(file, part, 0)?,
                Type::Name(inner) => match *inner {
                    Type::Contract(contract) => self.contract_type(contract, part)?,
                    _ => return None,
                },
                _ => return None,
            };
        }
        match found {
            Type::Name(inner) => Some(*inner),
            _ => None,
        }
    }

    /// A type that a contract or one of its bases declares.
    fn contract_type(&self, contract: usize, name: &str) -> Option<Type> {
        self.order(contract).0.iter().find_map(|&at| {
            let &found = self.contracts[at].names.types.get(name)?;
            Some(Type::Name(Box::new(Type::Declared(found))))
        })
    }

    /// A type at file level or the name of an imported file. Values and functions of the name do
    /// not count, so a variable called like its type leads to the type.
    fn file_type(&self, file: u32, name: &str, depth: usize) -> Option<Type> {
        if depth > DEPTH {
            return None;
        }
        self.seen_from(file, name).into_iter().find_map(|file| {
            let source = &self.files[&file];
            let names = &source.names;
            if let Some(&at) = names.contracts.get(name) {
                return Some(Type::Name(Box::new(Type::Contract(at))));
            }
            if let Some(&at) = names.types.get(name) {
                return Some(Type::Name(Box::new(Type::Declared(at))));
            }
            source
                .imports
                .get(name)?
                .iter()
                .find_map(|&(target, there)| match there {
                    "*" => Some(Type::File(target)),
                    there => self.file_type(target, there, depth + 1),
                })
        })
    }

    /// The files that declare a name and that a file sees, itself first.
    fn seen_from(&self, file: u32, name: &str) -> Vec<u32> {
        let (Some(declaring), Some(source)) = (self.declaring.get(name), self.files.get(&file))
        else {
            return Vec::new();
        };
        let mut seen = Vec::new();
        if declaring.binary_search(&file).is_ok() {
            seen.push(file);
        }
        if source.whole.is_empty() {
            return seen;
        }
        let reach = source.reach.get_or_init(|| {
            let mut reach: HashSet<u32> = HashSet::default();
            let mut open = source.whole.clone();
            while let Some(next) = open.pop() {
                if reach.insert(next)
                    && let Some(source) = self.files.get(&next)
                {
                    open.extend(&source.whole);
                }
            }
            reach
        });
        if reach.len() < declaring.len() {
            let mut others: Vec<u32> = reach
                .iter()
                .copied()
                .filter(|other| *other != file && declaring.binary_search(other).is_ok())
                .collect();
            others.sort_unstable();
            seen.extend(others);
        } else {
            seen.extend(
                declaring
                    .iter()
                    .filter(|other| **other != file && reach.contains(other)),
            );
        }
        seen
    }

    /// What a name means inside a contract, then in its file.
    fn name(&self, home: Home, name: &str, depth: usize) -> Option<Type> {
        let mut sure = true;
        if let Some(contract) = home.1 {
            match name {
                "this" => return Some(Type::Contract(contract)),
                "super" => return Some(Type::Super(contract)),
                _ => {}
            }
            if let Some(found) = self.inherited(contract, name, Access::Inside, depth + 1) {
                return Some(found);
            }
            sure = self.order(contract).1;
        }
        match self.global(home.0, name, depth) {
            Some(Type::Functions(functions, bound, _)) => {
                Some(Type::Functions(functions, bound, sure))
            }
            Some(found) => Some(found),
            None => builtin(name),
        }
    }

    /// A name at file level, its own or an imported one.
    fn global(&self, file: u32, name: &str, depth: usize) -> Option<Type> {
        if depth > DEPTH {
            return None;
        }
        if let Some(found) = self.file_type(file, name, depth + 1) {
            return Some(found);
        }
        let mut functions = Vec::new();
        for seen in self.seen_from(file, name) {
            let source = &self.files[&seen];
            if let Some(value) = source.names.values.get(name) {
                return self.read_type(value.home, value.type_name, depth + 1);
            }
            functions.extend(source.names.functions.get(name).into_iter().flatten());
            for &(target, there) in source.imports.get(name).into_iter().flatten() {
                match self.global(target, there, depth + 1) {
                    Some(Type::Functions(more, ..)) => functions.extend(more),
                    Some(found) => return Some(found),
                    None => {}
                }
            }
        }
        functions.sort_unstable();
        functions.dedup();
        (!functions.is_empty()).then_some(Type::Functions(functions, None, true))
    }

    /// A member of a contract or of its bases. A function hides those of the same parameters
    /// further up; `super` starts behind the contract and skips heads without a body.
    fn inherited(&self, contract: usize, name: &str, access: Access, depth: usize) -> Option<Type> {
        if depth > DEPTH {
            return None;
        }
        let (order, known) = self.order(contract);
        let above = access == Access::Above;
        let mut functions: Vec<usize> = Vec::new();
        let mut sure = true;
        for (place, &at) in order.iter().enumerate().skip(usize::from(above)) {
            let names = &self.contracts[at].names;
            let visible = |visibility: &str| match access {
                Access::Inside => at == contract || visibility != "private",
                Access::Above | Access::Named => visibility != "private",
                Access::Outside => matches!(visibility, "public" | "external"),
            };
            if let Some(&found) = names.types.get(name) {
                return Some(Type::Name(Box::new(Type::Declared(found))));
            }
            if functions.is_empty()
                && let Some(value) = names.values.get(name)
                && visible(value.visibility)
            {
                let type_name = self.read_type(value.home, value.type_name, depth + 1)?;
                return Some(match access {
                    Access::Inside | Access::Above => type_name,
                    Access::Named | Access::Outside => {
                        Type::Getter(value.symbol, Box::new(type_name))
                    }
                });
            }
            // Functions of one contract never hide each other.
            let nearer = functions.len();
            for &at in names.functions.get(name).into_iter().flatten() {
                let function = &self.functions[at];
                if visible(function.visibility)
                    && (!above || function.written)
                    && !functions[..nearer]
                        .iter()
                        .any(|&other| self.same_parameters(other, at))
                {
                    functions.push(at);
                    sure &= known || place == 0;
                }
            }
        }
        (!functions.is_empty()).then_some(Type::Functions(functions, None, sure))
    }

    fn same_parameters(&self, one: usize, two: usize) -> bool {
        let (one, two) = (&self.functions[one], &self.functions[two]);
        one.kind == two.kind
            && one.parameters.len() == two.parameters.len()
            && one.parameters.iter().zip(&two.parameters).all(|(a, b)| {
                a.0 == b.0 && is_basic(a.0)
                    || matches!(
                        (
                            self.read_type(one.home, a.0, 0),
                            self.read_type(two.home, b.0, 0)
                        ),
                        (Some(a), Some(b)) if a == b
                    )
            })
    }

    /// `onlyOwner` or the constructor of a base.
    fn modifier(&self, home: Home, name: &str) -> Option<Type> {
        match self.name(home, name, 0) {
            Some(Type::Functions(found, _, sure)) => {
                // The nearest one: a modifier has no overloads.
                let nearest = found
                    .into_iter()
                    .find(|&at| self.functions[at].kind == "modifier")?;
                Some(Type::Functions(vec![nearest], None, sure))
            }
            other => other,
        }
    }

    /// `object.name`
    fn member(&self, home: Home, object: &Type, name: &str, depth: usize) -> Option<Type> {
        if depth > DEPTH {
            return None;
        }
        let object = match object {
            Type::Getter(_, value) if !matches!(name, "selector" | "address") => value,
            object => object,
        };
        let own = match object {
            Type::Super(contract) => self.inherited(*contract, name, Access::Above, depth + 1),
            Type::Contract(contract) => self.inherited(*contract, name, Access::Outside, depth + 1),
            Type::File(file) => self.global(*file, name, depth + 1),
            Type::Name(inner) => match &**inner {
                Type::Contract(contract) => {
                    self.inherited(*contract, name, Access::Named, depth + 1)
                }
                Type::Declared(at) => match (self.types[*at].kind, name) {
                    (Kind::Enum, _) => self.types[*at]
                        .values
                        .iter()
                        .find(|(value, _)| *value == name)
                        .map(|(_, symbol)| Type::Getter(*symbol, Box::new(Type::Declared(*at)))),
                    (Kind::Named, "wrap" | "unwrap") => Some(Type::Builtin("cast")),
                    _ => None,
                },
                Type::Basic(_) if name == "concat" => Some((**inner).clone()),
                _ => None,
            },
            Type::Meta(inner) => match name {
                "interfaceId" => Some(basic("bytes4")),
                "name" => Some(basic("string")),
                "creationCode" | "runtimeCode" => Some(basic("bytes")),
                _ => Some((**inner).clone()),
            },
            Type::Declared(at) => {
                let declared = &self.types[*at];
                declared
                    .fields
                    .iter()
                    .find(|(field, _)| *field == name && declared.kind == Kind::Struct)
                    .and_then(|(_, type_name)| self.read_type(declared.home, type_name, depth + 1))
            }
            Type::Functions(..) | Type::Getter(..) => match name {
                "selector" => Some(basic("bytes4")),
                "address" => Some(basic("address")),
                _ => None,
            },
            Type::Array(element, _) => match name {
                "length" => Some(basic("uint256")),
                "push" => Some((**element).clone()),
                "pop" => Some(Type::Builtin("")),
                _ => None,
            },
            Type::Basic(kind) => match (kind.as_str(), name) {
                ("bytes", "length" | "push" | "pop") => Some(basic("uint256")),
                (kind, "length") if kind.starts_with("bytes") => Some(basic("uint8")),
                ("address" | "address_payable", _) => match name {
                    "balance" => Some(basic("uint256")),
                    "code" => Some(basic("bytes")),
                    "codehash" => Some(basic("bytes32")),
                    "call" | "delegatecall" | "staticcall" => {
                        Some(Type::Tuple(vec![Some(basic("bool")), Some(basic("bytes"))]))
                    }
                    "send" => Some(basic("bool")),
                    "transfer" => Some(Type::Builtin("")),
                    _ => None,
                },
                _ => None,
            },
            Type::Builtin(object) => environment(object, name),
            _ => None,
        };
        // Functions of a library join those of the type.
        let (mut extended, certain) = self.extensions(home, object, name, depth + 1);
        let value = || Some(Box::new(object.clone()));
        match own {
            Some(Type::Functions(mut functions, None, sure)) if !extended.is_empty() => {
                functions.append(&mut extended);
                Some(Type::Functions(functions, value(), sure && certain))
            }
            Some(own) => Some(own),
            None if extended.is_empty() => None,
            None => Some(Type::Functions(extended, value(), certain)),
        }
    }

    /// The functions that `using X for Y` adds to a value under a name, and whether no unknown
    /// base can hide one.
    fn extensions(&self, home: Home, value: &Type, name: &str, depth: usize) -> (Vec<usize>, bool) {
        let mut found = Vec::new();
        let mut sure = true;
        if depth > DEPTH
            || matches!(
                value,
                Type::Name(_) | Type::Super(_) | Type::File(_) | Type::Builtin(_) | Type::Meta(_)
            )
        {
            return (found, sure);
        }
        let value = match value {
            Type::Getter(_, inner) => inner,
            value => value,
        };
        let local = home
            .1
            .map(|contract| self.contracts[contract].names.using.as_slice())
            .unwrap_or_default();
        let file = self
            .files
            .get(&home.0)
            .map(|source| source.names.using.as_slice())
            .unwrap_or_default();
        let everywhere = owner_of(value)
            .and_then(|owner| self.everywhere.get(&owner))
            .map(Vec::as_slice)
            .unwrap_or_default();
        for using in local.iter().chain(file).chain(everywhere) {
            let functions = match using.what.strip_prefix('{') {
                Some(functions) => functions
                    .split(',')
                    .find(|function| function.rsplit('.').next() == Some(name))
                    .and_then(|function| {
                        let mut path = function.split('.');
                        let mut found = self.name(using.home, path.next()?, depth + 1)?;
                        for part in path {
                            found = self.member(using.home, &found, part, depth + 1)?;
                        }
                        Some(found)
                    }),
                None => match self.read_type(using.home, using.what, depth + 1) {
                    Some(Type::Contract(library)) => {
                        self.inherited(library, name, Access::Named, depth + 1)
                    }
                    _ => None,
                },
            };
            let Some(Type::Functions(functions, _, certain)) = functions else {
                continue;
            };
            if using.target != "*"
                && self
                    .read_type(using.home, using.target, 0)
                    .is_none_or(|target| !same(&target, value))
            {
                continue;
            }
            for at in functions {
                let function = &self.functions[at];
                let takes = function.kind == "function"
                    && function.parameters.first().is_some_and(|(first, _)| {
                        self.read_type(function.home, first, 0)
                            .is_none_or(|first| self.fits(value, &first))
                    });
                if takes && !found.contains(&at) {
                    found.push(at);
                    sure &= certain;
                }
            }
        }
        (found, sure)
    }

    /// The type of an expression.
    fn value(&self, home: Home, text: &str, depth: usize) -> Option<Type> {
        if depth > DEPTH {
            return None;
        }
        if let Some(type_name) = text.strip_prefix(':') {
            return self.read_type(home, type_name, depth + 1);
        }
        if let Some(type_name) = text.strip_prefix('=') {
            return Some(Type::Name(Box::new(basic(type_name))));
        }
        if let Some(literal) = text.strip_prefix('#') {
            let (kind, rest) = literal.split_at_checked(1)?;
            return match kind {
                "s" => Some(Type::Text(rest.parse().ok()?)),
                "x" => {
                    let (bytes, bits) = rest.split_once('.')?;
                    let bytes = bytes.parse().ok()?;
                    Some(if bytes == 20 {
                        basic("address")
                    } else {
                        Type::Number(false, bits.parse().ok(), Some(bytes))
                    })
                }
                _ => Some(Type::Number(false, literal.parse().ok(), None)),
            };
        }
        let Some(inside) = text
            .strip_prefix('(')
            .and_then(|text| text.strip_suffix(')'))
        else {
            return self.name(home, text, depth + 1);
        };
        let parts = parts(inside);
        let part = |at: usize| {
            parts
                .get(at)
                .and_then(|part| self.value(home, part, depth + 1))
                .map(read)
        };
        match *parts.first()? {
            "." => {
                let object = self.value(home, parts.get(1)?, depth + 1)?;
                self.member(home, &object, parts.get(2)?, depth + 1)
            }
            "[" => match part(1)? {
                Type::Array(element, _) | Type::Mapping(_, element) => Some(*element),
                Type::Basic(kind) if kind.starts_with("bytes") => Some(basic("bytes1")),
                // `uint256[3]` as an argument of `abi.decode`.
                Type::Name(element) => {
                    Some(Type::Name(Box::new(Type::Array(element, "_".to_owned()))))
                }
                _ => None,
            },
            "[]" => match part(1)? {
                Type::Name(element) => {
                    Some(Type::Name(Box::new(Type::Array(element, String::new()))))
                }
                _ => None,
            },
            ":" => part(1),
            "new" => self.read_type(home, parts.get(1)?, depth + 1),
            "type" => Some(Type::Meta(Box::new(self.read_type(
                home,
                parts.get(1)?,
                depth + 1,
            )?))),
            "-" => match part(1)? {
                Type::Number(_, bits, _) => Some(Type::Number(true, bits, None)),
                other => Some(other),
            },
            "+" => match (part(1), part(2)) {
                (Some(Type::Number(one, ..)), Some(Type::Number(two, ..))) => {
                    Some(Type::Number(one || two, None, None))
                }
                (Some(Type::Number(..)), other) | (other, Some(Type::Number(..))) => other,
                (Some(one), Some(two)) => {
                    if self.fits(&one, &two) {
                        Some(two)
                    } else {
                        Some(one)
                    }
                }
                (one, two) => one.or(two),
            },
            "?" => match (part(1), part(2)) {
                (Some(one), Some(two)) => {
                    let (one, two) = (mobile(one), mobile(two));
                    if self.fits(&one, &two) {
                        Some(two)
                    } else {
                        Some(one)
                    }
                }
                _ => None,
            },
            "t" => Some(Type::Tuple((1..parts.len()).map(part).collect())),
            "a" => {
                let size = (*parts.get(1)?).to_owned();
                Some(Type::Array(Box::new(mobile(part(2)?)), size))
            }
            "c" => self.result(home, &parts, depth),
            _ => None,
        }
    }

    /// The type that `(c callee argument ..)` returns.
    fn result(&self, home: Home, parts: &[&str], depth: usize) -> Option<Type> {
        let callee = self.value(home, parts.get(1)?, depth + 1)?;
        let arguments = || -> Vec<(Option<&str>, Option<Type>)> {
            parts[2..]
                .iter()
                .map(|argument| (None, self.value(home, argument, depth + 1).map(read)))
                .collect()
        };
        match callee {
            Type::Functions(functions, bound, _) => {
                let (fitting, _) = self.fitting(&functions, bound.as_deref(), &arguments());
                let results = |at: usize| -> Vec<Option<Type>> {
                    let function = &self.functions[at];
                    function
                        .results
                        .iter()
                        .map(|result| self.read_type(function.home, result, depth + 1))
                        .collect()
                };
                let mut results = fitting.iter().map(|&at| results(at));
                let first = results.next()?;
                // Overloads that all return the same need no choice.
                if results.any(|other| other != first) {
                    return None;
                }
                match first.len() {
                    1 => first.into_iter().next()?,
                    _ => Some(Type::Tuple(first)),
                }
            }
            Type::Getter(_, value) => {
                let mut value = *value;
                for _ in &parts[2..] {
                    value = match value {
                        Type::Array(element, _) | Type::Mapping(_, element) => *element,
                        _ => return None,
                    };
                }
                Some(value)
            }
            Type::Name(inner) => Some(*inner),
            Type::Builtin("cast") => {
                // `Amount.wrap(1)` and `Amount.unwrap(amount)`
                let callee = parts.get(1)?.strip_prefix("(. ")?.strip_suffix(')')?;
                let (name, function) = callee.rsplit_once(' ')?;
                let Type::Name(inner) = self.value(home, name, depth + 1)? else {
                    return None;
                };
                match (&*inner, function) {
                    (Type::Declared(at), "unwrap") => {
                        Some(basic(self.types[*at].fields.first()?.1))
                    }
                    _ => Some(*inner),
                }
            }
            Type::Builtin("decode") => {
                let types: Vec<Option<Type>> = match self.value(home, parts.get(3)?, depth + 1)? {
                    Type::Tuple(types) => types,
                    one => vec![Some(one)],
                }
                .into_iter()
                .map(|one| match one {
                    Some(Type::Name(inner)) => Some(*inner),
                    _ => None,
                })
                .collect();
                match types.len() {
                    1 => types.into_iter().next()?,
                    _ => Some(Type::Tuple(types)),
                }
            }
            Type::Builtin(_) => None,
            // What a function in a variable returns is not written down.
            Type::Basic(kind) if function_type(&kind).is_some() => None,
            // `x.call(data)`, `keccak256(data)`, `new Row(1)`
            other => Some(other),
        }
    }

    /// The functions that take the arguments, and whether every type was known.
    fn fitting(
        &self,
        functions: &[usize],
        bound: Option<&Type>,
        arguments: &[(Option<&str>, Option<Type>)],
    ) -> (Vec<usize>, bool) {
        let mut certain = true;
        let fitting = functions
            .iter()
            .copied()
            .filter(|&at| {
                let function = &self.functions[at];
                let mut parameters = function.parameters.as_slice();
                // `value.add(1)`: the value is the first argument, unless the function is one of
                // the type itself.
                if let Some(bound) = bound
                    && !self.is_member(bound, function)
                {
                    parameters = parameters.get(1..).unwrap_or_default();
                }
                parameters.len() == arguments.len()
                    && arguments
                        .iter()
                        .enumerate()
                        .all(|(place, (name, argument))| {
                            let parameter = match name {
                                Some(name) => {
                                    parameters.iter().find(|(_, parameter)| parameter == name)
                                }
                                None => parameters.get(place),
                            };
                            let Some((type_name, _)) = parameter else {
                                return false;
                            };
                            match (argument, self.read_type(function.home, type_name, 0)) {
                                (Some(argument), Some(parameter)) => {
                                    self.fits(argument, &parameter)
                                }
                                _ => {
                                    certain = false;
                                    true
                                }
                            }
                        })
            })
            .collect();
        (fitting, certain)
    }

    fn is_member(&self, value: &Type, function: &Function) -> bool {
        matches!((value, function.home.1), (Type::Contract(contract), Some(owner))
            if self.order(*contract).0.contains(&owner))
    }

    /// The function that is called: the language takes a call only if one overload fits.
    fn chosen(
        &self,
        functions: &[usize],
        bound: Option<&Type>,
        arguments: &[(Option<&str>, Option<Type>)],
        sure: bool,
    ) -> Option<Outcome> {
        let arguments: Vec<(Option<&str>, Option<Type>)> = arguments
            .iter()
            .map(|(name, argument)| (*name, argument.clone().map(read)))
            .collect();
        let (fitting, certain) = self.fitting(functions, bound, &arguments);
        let symbols = |functions: &[usize]| -> Vec<u32> {
            let mut symbols: Vec<u32> = functions
                .iter()
                .filter_map(|&at| self.functions[at].symbol)
                .collect();
            symbols.sort_unstable();
            symbols.dedup();
            symbols
        };
        let (symbols, confidence) = match (fitting.as_slice(), functions) {
            ([_], _) => (symbols(&fitting), confidence_of(sure)),
            // Nothing fits: something was read wrong, and a single function is still the one.
            ([], [_]) => (symbols(functions), Confidence::Inferred),
            ([], _) => return None,
            _ if certain => (symbols(&fitting[..1]), Confidence::Inferred),
            _ => (symbols(&fitting), Confidence::Inferred),
        };
        if symbols.is_empty() || symbols.len() > OVERLOADS {
            return (symbols.len() > OVERLOADS).then_some(Outcome::Ambiguous);
        }
        Some(Outcome::Targets(
            symbols
                .into_iter()
                .map(|symbol| (symbol, confidence))
                .collect(),
            confidence,
        ))
    }

    /// Whether a value can be given where a type is asked for.
    fn fits(&self, value: &Type, wanted: &Type) -> bool {
        if value == wanted {
            return true;
        }
        match (value, wanted) {
            (Type::Number(negative, bits, bytes), Type::Basic(kind)) => {
                if let Some(size) = sized(kind, "uint") {
                    !negative && bits.is_none_or(|bits| bits <= size)
                } else if let Some(size) = sized(kind, "int") {
                    bits.is_none_or(|bits| bits < size || *negative && bits <= size)
                } else if let Some(size) = sized(kind, "bytes") {
                    *bits == Some(0) || *bytes == Some(size)
                } else {
                    false
                }
            }
            (Type::Text(length), Type::Basic(kind)) => {
                matches!(kind.as_str(), "string" | "bytes")
                    || sized(kind, "bytes").is_some_and(|size| *length <= size)
            }
            (Type::Basic(one), Type::Basic(two)) => {
                one == "address_payable" && two == "address"
                    || ["uint", "int", "bytes"].iter().any(|family| {
                        matches!((sized(one, family), sized(two, family)), (Some(one), Some(two))
                            if one <= two)
                    })
            }
            (Type::Functions(functions, ..), Type::Basic(kind)) => {
                function_type(kind).is_some_and(|wanted| {
                    functions.iter().any(|&at| {
                        let given = &self.functions[at].parameters;
                        given.len() == wanted.len()
                            && given.iter().zip(&wanted).all(|((given, _), wanted)| {
                                given == wanted || !is_basic(given) || !is_basic(wanted)
                            })
                    })
                })
            }
            (Type::Contract(one), Type::Contract(two)) => {
                let (order, known) = self.order(*one);
                order.contains(two) || !known
            }
            (Type::Mapping(from, one), Type::Mapping(to, two)) => {
                one == two && (from.is_none() || to.is_none() || from == to)
            }
            (Type::Array(one, from), Type::Array(two, to)) => {
                (one == two || is_literal(one) && self.fits(one, two))
                    && (from == to || from == "_" || to == "_" || to.is_empty())
            }
            _ => false,
        }
    }
}

fn confidence_of(sure: bool) -> Confidence {
    if sure {
        Confidence::Exact
    } else {
        Confidence::Inferred
    }
}

fn owner_of(value: &Type) -> Option<Owner> {
    match value {
        Type::Contract(at) => Some((true, *at)),
        Type::Declared(at) => Some((false, *at)),
        _ => None,
    }
}

/// The linear order of a contract: C3 over the orders of its bases. A cycle or a base that does
/// not fit leaves it incomplete.
fn order_of(
    at: usize,
    bases: &[(Vec<usize>, bool)],
    orders: &mut Vec<Option<(Vec<usize>, bool)>>,
    open: &mut Vec<bool>,
    depth: usize,
) -> (Vec<usize>, bool) {
    if let Some(order) = &orders[at] {
        return order.clone();
    }
    if open[at] || depth > BASES {
        return (vec![at], false);
    }
    open[at] = true;
    let (parents, mut known) = (&bases[at].0, bases[at].1);
    let mut rows: Vec<std::collections::VecDeque<usize>> = Vec::new();
    for &parent in parents {
        let (order, complete) = order_of(parent, bases, orders, open, depth + 1);
        known &= complete;
        rows.push(order.into());
    }
    rows.push(parents.iter().copied().collect());
    let mut order = vec![at];
    loop {
        rows.retain(|row| !row.is_empty());
        let next = rows
            .iter()
            .filter_map(|row| row.front().copied())
            .find(|head| {
                rows.iter()
                    .all(|row| !row.iter().skip(1).any(|other| other == head))
            });
        let Some(next) = next else {
            known &= rows.is_empty();
            break;
        };
        for row in &mut rows {
            if row.front() == Some(&next) {
                row.pop_front();
            }
        }
        if !order.contains(&next) {
            order.push(next);
        }
    }
    open[at] = false;
    orders[at] = Some((order.clone(), known));
    (order, known)
}

/// The bits of `uint8`, the bytes of `bytes32`.
fn sized(kind: &str, family: &str) -> Option<u32> {
    kind.strip_prefix(family)?.parse().ok()
}

fn is_literal(value: &Type) -> bool {
    matches!(value, Type::Number(..) | Type::Text(_))
}

/// `using X for T` takes the type itself, whatever the data location or `payable`.
fn same(target: &Type, value: &Type) -> bool {
    target == value
        || matches!((target, value), (Type::Basic(one), Type::Basic(two))
            if one.trim_end_matches("_payable") == two.trim_end_matches("_payable"))
}

/// The type that a literal takes when it has to have one.
fn mobile(value: Type) -> Type {
    match value {
        Type::Number(false, Some(bits), _) => {
            basic(&format!("uint{}", bits.max(1).div_ceil(8) * 8))
        }
        Type::Number(true, Some(bits), _) => basic(&format!("int{}", (bits + 1).div_ceil(8) * 8)),
        Type::Text(_) => basic("string"),
        other => other,
    }
}

/// A getter that is named as a value.
fn read(value: Type) -> Type {
    match value {
        Type::Getter(_, inner) => *inner,
        other => other,
    }
}

/// The parameters of `function{address,Row}`.
fn function_type(name: &str) -> Option<Vec<&str>> {
    let inside = name.strip_prefix("function{")?.strip_suffix('}')?;
    Some(if inside.is_empty() {
        Vec::new()
    } else {
        inside.split(',').collect()
    })
}

fn is_basic(name: &str) -> bool {
    matches!(
        name,
        "address" | "address_payable" | "bool" | "string" | "bytes"
    ) || function_type(name).is_some()
        || ["uint", "int", "bytes"]
            .iter()
            .any(|family| sized(name, family).is_some())
        || name.starts_with("fixed")
        || name.starts_with("ufixed")
}

/// Names of the language that no declaration states.
fn builtin(name: &str) -> Option<Type> {
    Some(match name {
        "msg" => Type::Builtin("msg"),
        "block" => Type::Builtin("block"),
        "tx" => Type::Builtin("tx"),
        "abi" => Type::Builtin("abi"),
        "require" | "assert" | "revert" | "selfdestruct" | "suicide" => Type::Builtin(""),
        "keccak256" | "sha256" | "sha3" | "blockhash" | "blobhash" => basic("bytes32"),
        "ripemd160" => basic("bytes20"),
        "ecrecover" => basic("address"),
        "addmod" | "mulmod" | "gasleft" | "now" => basic("uint256"),
        _ => return None,
    })
}

/// `msg.sender`, `abi.encode`
fn environment(object: &str, name: &str) -> Option<Type> {
    Some(match (object, name) {
        ("msg", "sender") | ("tx", "origin") => basic("address"),
        ("block", "coinbase") => basic("address_payable"),
        ("msg", "data") => basic("bytes"),
        ("msg", "sig") => basic("bytes4"),
        ("block", "blockhash") => basic("bytes32"),
        ("msg" | "block" | "tx", _) => basic("uint256"),
        ("abi", "decode") => Type::Builtin("decode"),
        ("abi", _) => basic("bytes"),
        _ => return None,
    })
}
