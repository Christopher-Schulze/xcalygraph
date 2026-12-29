//! The routine that a Pascal call runs. `FList.Items[0].Clear` is followed from type to type,
//! `inherited Create(x)` starts at the parent, and of several overloads the one whose parameters
//! fit the arguments best is called (`src/extract/pascal_values.rs` reads the declarations).

use super::*;

/// Between arguments and parameters.
const NEXT: char = ';';
/// In front of the types of the elements of `[One, Two]`, `?` for one that is not read.
const LIST: &str = "#list,";
/// Between the parts of a path.
const STEP: char = '|';
/// More overloads than an answer names.
const OVERLOADS: usize = 4;
/// Steps through aliases and parents; longer chains are a cycle.
const CHAIN: usize = 24;

/// The declarations of all Pascal units.
#[derive(Default)]
pub(super) struct Pascal<'a> {
    units: HashMap<String, u32>,
    files: HashMap<u32, Unit<'a>>,
    types: Vec<Type<'a>>,
    by_name: HashMap<&'a str, Vec<usize>>,
    /// Names of the types and aliases that stand inside of types.
    inner_names: HashSet<&'a str>,
    /// Helpers per helped type.
    helpers: HashMap<&'a str, Vec<usize>>,
}

#[derive(Default)]
struct Unit<'a> {
    uses: Vec<u32>,
    /// Under `{$IF}` a name can have several meanings.
    aliases: HashMap<&'a str, Vec<&'a str>>,
    /// Aliases that only a type or a routine of the unit declares: no other unit sees them.
    inner_aliases: HashSet<&'a str>,
    variables: HashMap<&'a str, &'a str>,
    routines: HashMap<&'a str, Vec<Routine<'a>>>,
}

struct Type<'a> {
    file: u32,
    /// Without type parameters.
    name: &'a str,
    /// It stands inside of a type or a routine, so its bare name ends there.
    nested: bool,
    /// The type around it.
    outer: Option<usize>,
    /// Aliases and enumerations that it declares; no text under `{$IF}` with two meanings.
    aliases: HashMap<&'a str, &'a str>,
    /// It only promises its methods, a class has them itself or from the class above it.
    interface: bool,
    /// A value, never `nil`.
    record: bool,
    /// Names of the type parameters.
    generics: Vec<&'a str>,
    parents: Vec<&'a str>,
    routines: HashMap<&'a str, Vec<Routine<'a>>>,
    /// Fields and properties; `items[]` takes an index, `[]` is the default one.
    values: HashMap<&'a str, &'a str>,
}

#[derive(Clone)]
struct Routine<'a> {
    /// Where it is written, else where it is declared.
    symbol: Option<u32>,
    written: bool,
    mark: &'a str,
    parameters: Vec<&'a str>,
    result: &'a str,
    overload: bool,
}

/// A type as text and the unit that says it.
type Place = (u32, String);

/// A routine with its unit and the type that declares it.
type Found<'a> = (u32, Option<usize>, Routine<'a>);

fn fields(line: &str) -> (&str, [&str; 7]) {
    let mut parts = line.split('\t');
    let mark = parts.next().unwrap_or_default();
    (
        mark,
        std::array::from_fn(|_| parts.next().unwrap_or_default()),
    )
}

fn list(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(NEXT).collect()
    }
}

/// `tlist` and `tfoo` of `tlist<tfoo>`.
fn generic(text: &str) -> (&str, Vec<&str>) {
    let Some((name, rest)) = text.split_once('<') else {
        return (text, Vec::new());
    };
    let inside = rest.strip_suffix('>').unwrap_or(rest);
    let (mut parts, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (at, ch) in inside.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&inside[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&inside[from..]);
    (name, parts)
}

impl<'a> Index<'a> {
    fn pascal(&self) -> &Pascal<'a> {
        self.pascal.get_or_init(|| {
            let mut pascal = Pascal::default();
            let files: Vec<u32> = (0..self.input.files.len() as u32)
                .filter(|&file| self.file_type(file) == Some(FileType::Pascal))
                .collect();
            for &file in &files {
                let path = self.input.files[file as usize].path.to_ascii_lowercase();
                let name = path.rsplit('/').next().unwrap_or(&path);
                let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
                pascal.units.entry(stem.to_owned()).or_insert(file);
            }
            for &file in &files {
                let Some(facts) = self.facts(file) else {
                    continue;
                };
                let mut unit = Unit::default();
                let declarations = facts
                    .source_identity(SourceIdentityKind::PascalDeclarations, 0)
                    .unwrap_or_default();
                // The imports of the facts are sorted by name, the last unit of `uses` wins.
                let imported = facts
                    .imports
                    .iter()
                    .map(|import| import.spec.trim_end_matches(".pas").to_ascii_lowercase());
                let written = declarations
                    .lines()
                    .filter_map(|line| line.strip_prefix("U\t"))
                    .map(str::to_owned);
                for name in imported.chain(written) {
                    if let Some(&used) = pascal.units.get(&name) {
                        unit.uses.retain(|&known| known != used);
                        unit.uses.push(used);
                    }
                }
                self.read_pascal(file, declarations, unit, &mut pascal);
            }
            pascal
        })
    }

    fn read_pascal(
        &self,
        file: u32,
        declarations: &'a str,
        mut unit: Unit<'a>,
        pascal: &mut Pascal<'a>,
    ) {
        let first = pascal.types.len();
        for line in declarations.lines() {
            let (mark, [owner, name, third, fourth, fifth, sixth, seventh]) = fields(line);
            let own = |pascal: &Pascal<'a>, name: &str| {
                let base = generic(name).0;
                pascal
                    .by_name
                    .get(base)?
                    .iter()
                    .rev()
                    .find(|&&at| at >= first)
                    .copied()
            };
            match mark {
                "T" => {
                    let (base, generics) = generic(owner);
                    let outer = own(pascal, fourth);
                    let at = pascal.types.len();
                    pascal.types.push(Type {
                        file,
                        name: base,
                        nested: !fourth.is_empty(),
                        outer,
                        aliases: HashMap::default(),
                        interface: matches!(name, "interface" | "dispinterface"),
                        record: matches!(name, "record" | "object"),
                        generics,
                        parents: list(third),
                        routines: HashMap::default(),
                        values: HashMap::default(),
                    });
                    if outer.is_some() {
                        pascal.inner_names.insert(base);
                    }
                    match name.strip_prefix("helper:") {
                        Some(helped) => pascal.helpers.entry(helped).or_default().push(at),
                        None => pascal.by_name.entry(base).or_default().push(at),
                    }
                    // A helper can be named as well.
                    if name.starts_with("helper:") {
                        pascal.by_name.entry(base).or_default().push(at);
                    }
                }
                "A" => {
                    if third.is_empty() {
                        unit.inner_aliases.remove(owner);
                    } else if !unit.aliases.contains_key(owner) {
                        unit.inner_aliases.insert(owner);
                    }
                    if let Some(at) = own(pascal, third) {
                        pascal.inner_names.insert(owner);
                        pascal.types[at]
                            .aliases
                            .entry(owner)
                            .and_modify(|known| {
                                if *known != name {
                                    *known = "";
                                }
                            })
                            .or_insert(name);
                    }
                    let meanings = unit.aliases.entry(owner).or_default();
                    if !meanings.contains(&name) {
                        meanings.push(name);
                    }
                }
                "V" => {
                    unit.variables.insert(owner, name);
                }
                "F" | "R" => {
                    if let Some(at) = own(pascal, owner) {
                        pascal.types[at].values.insert(name, third);
                    }
                }
                "M" | "I" | "D" => {
                    let routine = Routine {
                        symbol: self.pascal_symbol(file, third, name),
                        written: mark == "I",
                        mark: fourth,
                        parameters: list(fifth),
                        result: sixth,
                        overload: !seventh.is_empty(),
                    };
                    let known = if owner.is_empty() {
                        unit.routines.entry(name).or_default()
                    } else {
                        let at = if mark == "I" {
                            pascal.body_type(first, owner)
                        } else {
                            own(pascal, owner)
                        };
                        let Some(at) = at else {
                            continue;
                        };
                        pascal.types[at].routines.entry(name).or_default()
                    };
                    if mark == "I" {
                        written(known, routine);
                    } else {
                        known.push(routine);
                    }
                }
                _ => {}
            }
        }
        pascal.files.insert(file, unit);
    }

    fn pascal_symbol(&self, file: u32, line: &str, name: &str) -> Option<u32> {
        let line: u32 = line.parse().ok()?;
        let symbols = &self.facts(file)?.symbols;
        let from = symbols.partition_point(|symbol| symbol.line < line);
        symbols[from..]
            .iter()
            .take_while(|symbol| symbol.line == line)
            .position(|symbol| {
                symbol.kind().is_callable() && symbol.name.eq_ignore_ascii_case(name)
            })
            .map(|at| self.base[file as usize] + (from + at) as u32)
    }

    /// The routine that a call names, as far as the declarations tell it.
    pub(super) fn pascal_call(
        &self,
        file: u32,
        reference: &Ref,
        line: &str,
        outcome: &Outcome,
    ) -> Option<Outcome> {
        // A routine inside the routine hides all others.
        if let Outcome::Targets(targets, _) = outcome
            && targets.iter().any(|&(target, _)| {
                self.symbols.get(target as usize).is_some_and(|symbol| {
                    symbol.parent != NONE && self.symbols[symbol.parent as usize].kind.is_callable()
                })
            })
        {
            return None;
        }
        let mut parts = line.splitn(3, '\t');
        let class = parts.next().unwrap_or_default();
        let path = parts.next().unwrap_or_default();
        let arguments: Vec<&str> = list(parts.next().unwrap_or_default());
        if path == "!" {
            return Some(Outcome::External);
        }
        // What is only read is a field unless the declarations show a function.
        let (path, read) = match path.strip_prefix('=') {
            Some(path) => (path, true),
            None => (path, false),
        };
        if path == "?" {
            return read.then_some(Outcome::External);
        }
        let pascal = self.pascal();
        let name = reference.name.to_ascii_lowercase();
        let name = name.trim_start_matches('&');
        let given: Vec<Option<Place>> = arguments
            .iter()
            .map(|argument| pascal.value(file, class, argument))
            .collect();
        let mut found: Vec<Found> = Vec::new();
        if path.is_empty() || path == "inherited" {
            if !class.is_empty()
                && let Some(at) = pascal.find_type(file, class)
            {
                let own = usize::from(path == "inherited");
                found = pascal.methods(at, name, own);
            }
            if found.is_empty() && path.is_empty() {
                if pascal.find_type(file, name).is_some() || pascal.alias(file, name).is_some() {
                    return None;
                }
                found = pascal.routines(file, name);
            }
        } else if let Some((home, type_name)) = pascal.value(file, class, path) {
            found = pascal.methods_of(home, &type_name, name);
        } else if let Some(&unit) = pascal.units.get(&path.replace(STEP, ".")) {
            // `Shop.Rows.Load(1)` names the unit.
            found = pascal.unit_routines(unit, name);
        }
        if found.is_empty() {
            return (read || path == "inherited").then_some(Outcome::External);
        }
        pascal.choose(&found, &given)
    }
}

/// Joins a written routine with its declaration.
fn written<'a>(known: &mut Vec<Routine<'a>>, routine: Routine<'a>) {
    let class = routine.mark == "class constructor";
    let open =
        |other: &&mut Routine| !other.written && (other.mark == "class constructor") == class;
    let same = known.iter_mut().filter(open).find(|other| {
        other.parameters.len() == routine.parameters.len()
            && other
                .parameters
                .iter()
                .zip(&routine.parameters)
                .all(|(one, two)| one.trim_end_matches('?') == two.trim_end_matches('?'))
    });
    let declaration = match same {
        Some(declaration) => Some(declaration),
        None => {
            // The types may be written in another way: `Integer` and `Int32`.
            let mut close = known.iter_mut().filter(open).filter(|other| {
                other.parameters.len() == routine.parameters.len() || routine.parameters.is_empty()
            });
            let first = close.next();
            if close.next().is_some() { None } else { first }
        }
    };
    match declaration {
        Some(declaration) => {
            declaration.symbol = routine.symbol.or(declaration.symbol);
            declaration.written = true;
        }
        None => known.push(routine),
    }
}

/// What a built-in type is, if it is one.
#[derive(Clone, Copy, PartialEq)]
enum Basic {
    Integer(&'static str),
    Float(&'static str),
    Text(&'static str),
    Char,
    Boolean,
    Pointer,
    Variant,
}

fn basic(name: &str) -> Option<Basic> {
    Some(match name {
        "byte" | "uint8" => Basic::Integer("uint8"),
        "shortint" | "int8" => Basic::Integer("int8"),
        "word" | "uint16" => Basic::Integer("uint16"),
        "smallint" | "int16" => Basic::Integer("int16"),
        "cardinal" | "longword" | "dword" | "uint32" | "fixeduint" => Basic::Integer("uint32"),
        "integer" | "longint" | "int32" | "fixedint" => Basic::Integer("int32"),
        "int64" => Basic::Integer("int64"),
        "uint64" | "qword" => Basic::Integer("uint64"),
        "nativeint" | "ptrint" => Basic::Integer("nativeint"),
        "nativeuint" | "ptruint" | "sizeuint" => Basic::Integer("nativeuint"),
        "sizeint" => Basic::Integer("nativeint"),
        "single" => Basic::Float("single"),
        "double" | "real" => Basic::Float("double"),
        "extended" => Basic::Float("extended"),
        "currency" => Basic::Float("currency"),
        "string" => Basic::Text("string"),
        "ansistring" => Basic::Text("ansistring"),
        "unicodestring" => Basic::Text("unicodestring"),
        "widestring" => Basic::Text("widestring"),
        "utf8string" => Basic::Text("utf8string"),
        "rawbytestring" => Basic::Text("rawbytestring"),
        "shortstring" => Basic::Text("shortstring"),
        "char" | "ansichar" | "widechar" => Basic::Char,
        "boolean" | "bytebool" | "wordbool" | "longbool" => Basic::Boolean,
        "pointer" | "pbyte" | "pchar" | "pansichar" | "pwidechar" | "pword" | "pinteger"
        | "plongint" | "pcardinal" | "plongword" | "puint8" | "puint16" | "puint32" | "puint64"
        | "pint32" | "pint64" | "pqword" | "psingle" | "pdouble" | "ppointer" => Basic::Pointer,
        "variant" | "olevariant" => Basic::Variant,
        _ => return None,
    })
}

/// How well an argument fits: the type itself, a type of the same family, or nothing known.
const SAME: u32 = 100;
const NEAR: u32 = 60;
const FAR: u32 = 30;
const OPEN: u32 = 1;

impl<'a> Pascal<'a> {
    /// The type of a unit, whose types start at `first`, that `TShop.TRow` of a body names. Under
    /// `{$IF}` a type can be declared twice; the last one has the bodies.
    fn body_type(&self, first: usize, path: &str) -> Option<usize> {
        let (base, _) = generic(path);
        let mut parts = base.split('.');
        let named = |name: &str| {
            let all = self.by_name.get(name).map_or(&[][..], Vec::as_slice);
            all.iter().rev().copied().take_while(move |&at| at >= first)
        };
        let name = parts.next()?;
        let mut at = named(name)
            .find(|&at| !self.types[at].nested)
            .or_else(|| named(name).next())?;
        for part in parts {
            at = self.inner(at, part)?;
        }
        Some(at)
    }

    /// The type `name` that stands directly in the type `outer`.
    fn inner(&self, outer: usize, name: &str) -> Option<usize> {
        let named = self.by_name.get(generic(name).0)?;
        named
            .iter()
            .rev()
            .copied()
            .find(|&at| self.types[at].outer == Some(outer))
    }

    /// `tshop.trow` for a type in a type: its bare name means nothing outside.
    fn path_of(&self, at: usize) -> String {
        let mut path = self.types[at].name.to_owned();
        let mut outer = self.types[at].outer;
        while let Some(at) = outer {
            path = format!("{}.{path}", self.types[at].name);
            outer = self.types[at].outer;
        }
        path
    }

    /// The type `name` that a unit declares itself or gets from the unit used last, outside of
    /// other types; else the only one of the project, which may come through a used unit.
    fn outside(&self, file: u32, name: &str, count: Option<usize>) -> Option<usize> {
        let named = self.by_name.get(name)?;
        let fitting = |&at: &usize| {
            let declared = &self.types[at];
            !declared.nested && count.is_none_or(|count| declared.generics.len() == count)
        };
        let of_file = |home: u32| {
            named
                .iter()
                .rev()
                .copied()
                .filter(fitting)
                .find(|&at| self.types[at].file == home)
        };
        let uses = self.files.get(&file).map_or(&[][..], |unit| &unit.uses);
        of_file(file)
            .or_else(|| uses.iter().rev().find_map(|&used| of_file(used)))
            .or_else(|| {
                let mut all = named.iter().rev().copied().filter(fitting);
                let last = all.next()?;
                all.all(|at| self.types[at].file == self.types[last].file)
                    .then_some(last)
            })
    }

    /// The type that a text of a unit names, `trow<tkey>` or `tshop.trow`. A type inside of
    /// another one is known by its bare name in its own unit only, and not if a used unit has a
    /// type of that name as well: the text does not say where it stands.
    fn find_type(&self, file: u32, name: &str) -> Option<usize> {
        let (base, arguments) = generic(name);
        let mut parts = base.split('.');
        let first = parts.next()?;
        if first.len() < base.len() {
            let mut at = self.outside(file, first, None)?;
            for part in parts {
                at = self.inner(at, part)?;
            }
            return Some(at);
        }
        let outside = self.outside(file, base, Some(arguments.len()));
        if outside.is_some_and(|at| self.types[at].file == file) {
            return outside;
        }
        let mut nested = self.by_name.get(base)?.iter().rev().copied().filter(|&at| {
            let declared = &self.types[at];
            declared.nested && declared.file == file && declared.generics.len() == arguments.len()
        });
        let Some(last) = nested.next() else {
            return outside;
        };
        let used = outside.is_some_and(|at| {
            let unit = self.files.get(&file);
            unit.is_some_and(|unit| unit.uses.contains(&self.types[at].file))
        });
        let path = self.path_of(last);
        (!used && nested.all(|at| self.path_of(at) == path)).then_some(last)
    }

    fn alias(&self, file: u32, name: &str) -> Option<Place> {
        let (base, arguments) = generic(name);
        let own = |home: u32| {
            let unit = self.files.get(&home)?;
            let aliases = &unit.aliases;
            let hidden = |alias: &str| home != file && unit.inner_aliases.contains(alias);
            if let Some(targets) = aliases.get(name).filter(|_| !hidden(name)) {
                return match targets.as_slice() {
                    [only] => Some((home, (*only).to_owned())),
                    _ => None,
                };
            }
            if arguments.is_empty() {
                return None;
            }
            // `TRows<T> = array of T`
            aliases.iter().find_map(|(alias, targets)| {
                let target = targets.first()?;
                let (other, names) = generic(alias);
                (other == base && names.len() == arguments.len() && !hidden(alias))
                    .then(|| (home, substitute(target, &names, &arguments)))
            })
        };
        let unit = self.files.get(&file)?;
        let used = || unit.uses.iter().rev().find_map(|&used| own(used));
        let mine = own(file);
        // As for types: the text does not say whether it stands where the inner one is known.
        if mine.is_some() && unit.inner_aliases.contains(name) && used().is_some() {
            return None;
        }
        mine.or_else(used)
    }

    /// `Horse.Request.THorseRequest` is `THorseRequest` of that unit; `TShop.TRow` stays.
    fn of_unit(&self, (file, name): Place) -> Place {
        let base = name.find('<').unwrap_or(name.len());
        let start = name.len() - behind_kind(&name).len();
        let path = &name[start..base.max(start)];
        let Some(last) = path.rfind('.') else {
            return (file, name);
        };
        if self.find_type(file, path).is_some() {
            return (file, name);
        }
        let unit = path
            .rmatch_indices('.')
            .find_map(|(at, _)| Some((at, *self.units.get(&path[..at])?)));
        let kind = &name[..start];
        if let Some((at, home)) = unit {
            return (home, format!("{kind}{}", &name[start + at + 1..]));
        }
        // `TShop.TKind`, where the type declares an alias or an enumeration.
        let written = &name[start + last + 1..];
        let Some(outer) = self.find_type(file, &path[..last]) else {
            return (file, format!("{kind}{written}"));
        };
        let declared = &self.types[outer];
        let text = match declared.aliases.get(written) {
            Some(&target) if !matches!(target, "" | "enum" | "record") => target,
            _ => written,
        };
        (declared.file, format!("{kind}{text}"))
    }

    /// The text of a type as the type `at` says it: what this one, a type above it or one around
    /// it declares inside hides every other type of the name, `tshop.tkey` for `tkey`.
    fn seen_in(&self, file: u32, at: Option<usize>, text: &str) -> Place {
        let name = behind_kind(text);
        let mut around = at.filter(|_| self.inner_names.contains(name));
        while let Some(from) = around {
            for class in self.above(from) {
                if let Some(path) = self.inner_path(class, name) {
                    let kind = &text[..text.len() - name.len()];
                    return (self.types[class].file, format!("{kind}{path}"));
                }
            }
            around = self.types[from].outer;
        }
        (file, text.to_owned())
    }

    /// `tshop.tkey` of a type or alias `tkey` that `class` itself declares inside.
    fn inner_path(&self, class: usize, name: &str) -> Option<String> {
        match self.inner(class, name) {
            Some(inner) => Some(self.place_of(inner, name).1),
            None => self.types[class]
                .aliases
                .contains_key(name)
                .then(|| format!("{}.{name}", self.path_of(class))),
        }
    }

    fn is_enumeration(&self, file: u32, name: &str) -> bool {
        self.find_type(file, name).is_none()
            && self
                .alias(file, name)
                .is_some_and(|(_, target)| target == "enum")
    }

    /// The type behind every other name of it.
    fn meant(&self, file: u32, name: &str) -> Place {
        let mut place = (file, name.to_owned());
        for _ in 0..CHAIN {
            place = self.of_unit(place);
            if self.find_type(place.0, &place.1).is_some() {
                break;
            }
            match self.alias(place.0, &place.1) {
                // An enumeration or record is known by its name.
                Some((_, target)) if matches!(target.as_str(), "enum" | "record") => break,
                Some(next) if next.1 != place.1 => place = next,
                _ => break,
            }
        }
        place
    }

    /// The type and those above it, each with the names of its parameters filled in.
    fn above(&self, at: usize) -> Vec<usize> {
        let mut found = vec![at];
        let mut next = 0;
        while let Some(&at) = found.get(next) {
            next += 1;
            if found.len() > CHAIN {
                break;
            }
            for parent in &self.types[at].parents {
                let (home, name) = self.meant(self.types[at].file, parent);
                if let Some(parent) = self.find_type(home, &name)
                    && !found.contains(&parent)
                {
                    found.push(parent);
                }
            }
        }
        found
    }

    /// The methods `name` of the nearest type that has one. What `overload` marks stands beside
    /// the methods above it, except for those with the same parameters.
    fn methods(&self, at: usize, name: &str, skip: usize) -> Vec<Found<'a>> {
        let mut found = Vec::new();
        let interface = self.types[at].interface;
        for at in self.above(at).into_iter().skip(skip) {
            let declared = &self.types[at];
            if declared.interface && !interface {
                continue;
            }
            let own = declared
                .routines
                .get(name)
                .into_iter()
                .flatten()
                .filter(|routine| routine.mark != "class constructor");
            let mut hides = false;
            for routine in own {
                hides |= !routine.overload;
                let known = found.iter().any(|(_, _, other): &Found| {
                    other.parameters.len() == routine.parameters.len()
                        && other
                            .parameters
                            .iter()
                            .zip(&routine.parameters)
                            .all(|(one, two)| {
                                one.trim_end_matches('?') == two.trim_end_matches('?')
                            })
                });
                if !known {
                    found.push((declared.file, Some(at), routine.clone()));
                }
            }
            if hides {
                break;
            }
        }
        found
    }

    /// The methods of a type or of its helpers.
    fn methods_of(&self, file: u32, type_name: &str, name: &str) -> Vec<Found<'a>> {
        let (home, meant) = self.meant(file, type_name);
        for written in [type_name, meant.as_str()] {
            for &helper in self.helpers.get(written).into_iter().flatten() {
                let found = self.methods(helper, name, 0);
                if !found.is_empty() {
                    return found;
                }
            }
        }
        let meant = meant
            .strip_prefix("class of ")
            .or_else(|| meant.strip_prefix('^'))
            .unwrap_or(&meant);
        self.find_type(home, meant)
            .map(|at| self.methods(at, name, 0))
            .unwrap_or_default()
    }

    fn unit_routines(&self, unit: u32, name: &str) -> Vec<Found<'a>> {
        self.files
            .get(&unit)
            .and_then(|declared| declared.routines.get(name))
            .into_iter()
            .flatten()
            .map(|routine| (unit, None, routine.clone()))
            .collect()
    }

    /// Routines outside types: of the unit itself, else of the unit used last.
    fn routines(&self, file: u32, name: &str) -> Vec<Found<'a>> {
        let own = self.unit_routines(file, name);
        if !own.is_empty() {
            return own;
        }
        let uses = self.files.get(&file).map_or(&[][..], |unit| &unit.uses);
        uses.iter()
            .rev()
            .map(|&used| self.unit_routines(used, name))
            .find(|found| !found.is_empty())
            .unwrap_or_default()
    }

    /// The type of a path: `:tlist|items[]|head()`, `fhead`, `tshop|create()`.
    fn value(&self, file: u32, class: &str, path: &str) -> Option<Place> {
        let mut steps: Vec<&str> = path.split(STEP).collect();
        let (mut file, mut class) = (file, class);
        // `Shop.Rows.TRow.Create` names the unit first.
        let unit = (1..steps.len())
            .rev()
            .find_map(|count| Some((count, *self.units.get(&steps[..count].join("."))?)));
        if let Some((count, unit)) = unit
            && self.name(file, class, split_marks(steps[0]).0).is_none()
        {
            steps.drain(..count);
            (file, class) = (unit, "");
        }
        let mut steps = steps.into_iter();
        let first = steps.next()?;
        let (name, marks) = split_marks(first);
        let place = if let Some(type_name) = name.strip_prefix(':') {
            let at = Some(class)
                .filter(|class| !class.is_empty())
                .and_then(|class| self.find_type(file, class));
            match type_name.strip_prefix(LIST) {
                Some(elements) => {
                    let elements = elements.split(',');
                    let elements: Vec<String> = elements
                        .map(|element| self.seen_in(file, at, element).1)
                        .collect();
                    (file, format!("{LIST}{}", elements.join(",")))
                }
                None => self.seen_in(file, at, type_name),
            }
        } else if name == "self" {
            (file, class.to_owned())
        } else {
            let cast =
                marks.starts_with("()") && (basic(name).is_some() || name.starts_with(['p', 't']));
            self.name(file, class, name).or_else(|| {
                // A type inside of another one is not known here.
                let known = self.find_type(file, name).is_some();
                (cast && !known).then(|| (file, name.to_owned()))
            })?
        };
        // `PByte(Buffer)` and `TRow(Item)` are of the type they name.
        let marks = if name.starts_with(':') {
            marks
        } else {
            marks.strip_prefix("()").unwrap_or(marks)
        };
        let mut place = self.marks(place, marks)?;
        for step in steps {
            let (name, marks) = split_marks(step);
            place = self.member(place, name, marks)?;
        }
        Some(place)
    }

    /// The type of a bare name: a member of the class, a variable, a function or the type itself.
    fn name(&self, file: u32, class: &str, name: &str) -> Option<Place> {
        if !class.is_empty()
            && let Some(at) = self.find_type(file, class)
        {
            for at in self.above(at) {
                let declared = &self.types[at];
                if let Some(type_name) = declared.values.get(name) {
                    return Some(self.seen_in(declared.file, Some(at), type_name));
                }
                if let Some(routine) = declared.routines.get(name).and_then(|all| all.first()) {
                    let (home, text) = result(declared.file, routine, class)?;
                    return Some(self.seen_in(home, Some(at), &text));
                }
                if let Some(path) = self.inner_path(at, name) {
                    return Some((declared.file, path));
                }
            }
            let mut outer = self.types[at].outer;
            while let Some(at) = outer {
                if let Some(path) = self.inner_path(at, name) {
                    return Some((self.types[at].file, path));
                }
                outer = self.types[at].outer;
            }
        }
        let units = std::iter::once(file).chain(
            self.files
                .get(&file)
                .into_iter()
                .flat_map(|unit| unit.uses.iter().rev().copied()),
        );
        for unit in units {
            let Some(declared) = self.files.get(&unit) else {
                continue;
            };
            if let Some(type_name) = declared.variables.get(name) {
                return Some((unit, (*type_name).to_owned()));
            }
            if let Some(routine) = declared.routines.get(name).and_then(|all| all.first()) {
                return result(unit, routine, class);
            }
        }
        // What stands inside of a type is known there only, see above.
        let seen = self.find_type(file, name);
        if seen.is_some_and(|at| self.types[at].outer.is_none()) {
            return Some((file, name.to_owned()));
        }
        let (base, arguments) = generic(name);
        if let Some(at) = self.outside(file, base, Some(arguments.len())) {
            return Some((self.types[at].file, name.to_owned()));
        }
        self.alias(file, name)
            .is_some()
            .then(|| (file, name.to_owned()))
    }

    /// A type inside of another one as a value names it; `name` has its type arguments.
    fn place_of(&self, at: usize, name: &str) -> Place {
        let arguments = &name[generic(name).0.len()..];
        (
            self.types[at].file,
            format!("{}{arguments}", self.path_of(at)),
        )
    }

    /// The type of a member, with the arguments of a generic type filled in.
    fn member(&self, place: Place, name: &str, marks: &str) -> Option<Place> {
        let (home, type_name) = self.meant(place.0, &place.1);
        let plain = type_name
            .strip_prefix("class of ")
            .or_else(|| type_name.strip_prefix('^'))
            .unwrap_or(&type_name);
        let (_, arguments) = generic(plain);
        let indexed = marks.starts_with("[]").then(|| format!("{name}[]"));
        // `TColor.Red`
        if self.is_enumeration(home, plain) {
            return Some((home, type_name));
        }
        // `TRows.Create(One, Two)` makes the array.
        if name == "create" && plain.starts_with("array of ") {
            let marks = marks.strip_prefix("()").unwrap_or(marks);
            return self.marks((home, plain.to_owned()), marks);
        }
        let Some(at) = self.find_type(home, plain) else {
            // Lists of the runtime library: `Rows.Items[0]`.
            let element = matches!(name, "items" | "first" | "last") && !arguments.is_empty();
            let rest = marks.strip_prefix("[]").unwrap_or(marks);
            return (element && (name != "items" || indexed.is_some()))
                .then(|| arguments.last().map(|last| (home, (*last).to_owned())))
                .flatten()
                .and_then(|place| self.marks(place, rest.strip_prefix("()").unwrap_or(rest)));
        };
        for at in self.above(at) {
            let declared = &self.types[at];
            let fill = |text: &str| substitute(text, &declared.generics, &arguments);
            if let Some(indexed) = &indexed
                && let Some(type_name) = declared.values.get(indexed.as_str())
            {
                let place = self.seen_in(declared.file, Some(at), &fill(type_name));
                return self.marks(place, &marks[2..]);
            }
            if let Some(type_name) = declared.values.get(name) {
                let place = self.seen_in(declared.file, Some(at), &fill(type_name));
                return self.marks(place, marks);
            }
            if let Some(routine) = declared.routines.get(name).and_then(|all| all.first()) {
                let (file, text) = result(declared.file, routine, plain)?;
                let place = self.seen_in(file, Some(at), &fill(&text));
                return self.marks(place, marks.strip_prefix("()").unwrap_or(marks));
            }
        }
        // `TFactory.TRows`, a type inside a type.
        self.above(at)
            .into_iter()
            .find_map(|outer| Some((self.types[outer].file, self.inner_path(outer, name)?)))
    }

    /// `[]`, `^` and `()` behind a value.
    fn marks(&self, mut place: Place, marks: &str) -> Option<Place> {
        let mut rest = marks;
        while !rest.is_empty() {
            if let Some(next) = rest.strip_prefix("[]") {
                place = self.element(&place)?;
                rest = next;
            } else if let Some(next) = rest.strip_prefix('^') {
                let (home, name) = self.meant(place.0, &place.1);
                place = (home, name.strip_prefix('^').unwrap_or(&name).to_owned());
                rest = next;
            } else {
                // `Load()` of a function, `TRow(Item)` of a type.
                rest = rest.strip_prefix("()")?;
            }
        }
        Some(place)
    }

    fn element(&self, place: &Place) -> Option<Place> {
        let (home, name) = self.meant(place.0, &place.1);
        if let Some(element) = name.strip_prefix("array of ") {
            return Some((home, element.to_owned()));
        }
        if matches!(basic(&name), Some(Basic::Text(_))) {
            return Some((home, "char".to_owned()));
        }
        if let Some(at) = self.find_type(home, &name) {
            let arguments = generic(&name).1;
            return self.above(at).into_iter().find_map(|at| {
                let declared = &self.types[at];
                let type_name = declared.values.get("[]")?;
                let text = substitute(type_name, &declared.generics, &arguments);
                Some(self.seen_in(declared.file, Some(at), &text))
            });
        }
        let (base, arguments) = generic(&name);
        matches!(
            base,
            "tarray" | "tlist" | "tobjectlist" | "tdictionary" | "tobjectdictionary"
        )
        .then(|| arguments.last().map(|last| (home, (*last).to_owned())))
        .flatten()
    }

    /// The overload that fits best; several that fit alike are possible.
    fn choose(&self, found: &[Found<'a>], given: &[Option<Place>]) -> Option<Outcome> {
        let mut fitting: Vec<(u32, u32)> = Vec::new();
        let mut certain = true;
        for (home, at, routine) in found {
            let Some(symbol) = routine.symbol else {
                continue;
            };
            let required = routine
                .parameters
                .iter()
                .filter(|parameter| !parameter.ends_with('?'))
                .count();
            if given.len() > routine.parameters.len() || given.len() < required {
                continue;
            }
            let mut sum = 0;
            let fits = given
                .iter()
                .zip(&routine.parameters)
                .all(|(argument, parameter)| {
                    let fit = match argument {
                        Some(argument) => {
                            let wanted = parameter.trim_end_matches('?');
                            let (home, wanted) = self.seen_in(*home, *at, wanted);
                            // `[1, 2]` is a set of numbers and an array.
                            certain &=
                                !argument.1.starts_with(LIST) || !self.is_number_set(home, &wanted);
                            self.fit(argument, (home, &wanted))
                        }
                        None => Some(OPEN),
                    };
                    certain &= fit != Some(OPEN);
                    sum += fit.unwrap_or(0);
                    fit.is_some()
                });
            // An override stands for the method above it.
            if fits && !fitting.iter().any(|&(other, _)| other == symbol) {
                fitting.push((symbol, sum));
            }
        }
        let best = fitting.iter().map(|&(_, sum)| sum).max();
        let Some(best) = best else {
            // Every known overload refuses the arguments, so something was read wrong.
            let only = found.first().and_then(|(_, _, routine)| routine.symbol);
            return (found.len() == 1).then(|| single(only)).flatten();
        };
        let chosen: Vec<u32> = fitting
            .iter()
            .filter(|&&(_, sum)| sum == best)
            .map(|&(symbol, _)| symbol)
            .collect();
        let nearest = found
            .iter()
            .filter_map(|(_, _, routine)| routine.symbol)
            .find(|symbol| chosen.contains(symbol));
        if chosen.len() == 1 || given.is_empty() {
            let exact = fitting.len() == 1 || certain;
            return if exact {
                single(nearest)
            } else {
                nearest.map(|symbol| {
                    Outcome::Targets(
                        smallvec::smallvec![(symbol, Confidence::Inferred)],
                        Confidence::Inferred,
                    )
                })
            };
        }
        // The same parameters in a class and above it: the nearest one overrides.
        if certain {
            return single(nearest);
        }
        (chosen.len() <= OVERLOADS).then(|| {
            Outcome::Targets(
                chosen
                    .into_iter()
                    .map(|symbol| (symbol, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            )
        })
    }

    /// `set of Byte`
    fn is_number_set(&self, home: u32, name: &str) -> bool {
        let (_, meant) = self.meant(home, name);
        let item = meant.strip_prefix("set of ");
        item.is_some_and(|item| basic(item).is_some())
    }

    /// `[One, Two]` goes to an open array and to a set, as well as its worst element does.
    fn list_fit(&self, from: u32, elements: &str, (home, wanted): (u32, &str)) -> Option<u32> {
        let (base, arguments) = generic(wanted);
        let item = ["array of ", "set of "]
            .iter()
            .find_map(|kind| wanted.strip_prefix(kind))
            .or_else(|| (base == "tarray" && arguments.len() == 1).then(|| arguments[0]));
        let Some(item) = item else {
            let other = !matches!(basic(wanted), None | Some(Basic::Variant))
                || self.is_enumeration(home, wanted);
            return (!other).then_some(OPEN);
        };
        let mut worst = SAME;
        for element in elements.split(',') {
            // `array of const` takes anything.
            let fit = match element {
                "?" | "" => OPEN,
                _ if item == "const" => NEAR,
                _ => self.fit(&(from, element.to_owned()), (home, item))?,
            };
            worst = worst.min(fit);
        }
        // The best one for whole numbers is a set of small ones as well as an array of `Integer`.
        let set = wanted.starts_with("set of ") && worst == NEAR;
        Some(if set { NEAR + 2 } else { worst })
    }

    /// Nothing if the argument cannot go to the parameter.
    fn fit(&self, (from, argument): &Place, (home, parameter): (u32, &str)) -> Option<u32> {
        if parameter.is_empty() || parameter == "*" {
            return Some(OPEN);
        }
        let (wanted_home, wanted) = self.meant(home, parameter);
        let named = self.is_enumeration(wanted_home, &wanted);
        if let Some(literal) = argument.strip_prefix('#') {
            if let Some(elements) = argument.strip_prefix(LIST) {
                return self.list_fit(*from, elements, (wanted_home, &wanted));
            }
            // A record is never `nil`.
            let record = literal == "nil"
                && self
                    .find_type(wanted_home, &wanted)
                    .is_some_and(|class| self.types[class].record);
            return if named || record {
                None
            } else {
                literal_fit(literal, &wanted)
            };
        }
        let (given_home, given) = self.meant(*from, argument);
        if given == wanted {
            // Two units can have a type of one name.
            let one = self.find_type(given_home, &given);
            let two = self.find_type(wanted_home, &wanted);
            if one == two || one.is_none() || two.is_none() {
                return Some(SAME);
            }
        }
        if named || self.is_enumeration(given_home, &given) {
            // An enumeration goes to its own type only; an unknown name may be another one for it.
            let other = if named { &given } else { &wanted };
            let known = basic(other).is_some()
                || self.find_type(home, other).is_some()
                || self.is_enumeration(home, other);
            return (!known).then_some(OPEN);
        }
        // Classes of the runtime library.
        if given == "tstringlist" && wanted == "tstrings" {
            return Some(NEAR);
        }
        match (basic(&given), basic(&wanted)) {
            // Another typed pointer needs a cast.
            (Some(Basic::Pointer), Some(Basic::Pointer)) => {
                return (given == "pointer" || wanted == "pointer").then_some(NEAR);
            }
            (Some(given), Some(wanted)) => return basic_fit(given, wanted),
            (Some(Basic::Variant), _) | (_, Some(Basic::Variant)) => return Some(OPEN),
            (Some(Basic::Pointer), None) | (None, Some(Basic::Pointer)) => {
                return Some(FAR);
            }
            _ => {}
        }
        let array = |name: &str| {
            name.strip_prefix("array of ")
                .map(str::to_owned)
                .or_else(|| {
                    let (base, arguments) = generic(name);
                    (base == "tarray" && arguments.len() == 1).then(|| arguments[0].to_owned())
                })
        };
        match (array(&given), array(&wanted)) {
            (Some(given), Some(wanted)) => {
                let one = self.meant(given_home, &given).1;
                let two = self.meant(wanted_home, &wanted).1;
                let same = one == two || basic(&one).is_some() && basic(&one) == basic(&two);
                return if same {
                    Some(SAME)
                } else if array(&one).is_some() != array(&two).is_some()
                    || basic(&one).is_some() && basic(&two).is_some()
                {
                    None
                } else {
                    Some(OPEN)
                };
            }
            (Some(_), None) | (None, Some(_)) => {
                let other = if array(&given).is_some() {
                    &wanted
                } else {
                    &given
                };
                let known = basic(other).is_some() || self.find_type(home, other).is_some();
                return (!known).then_some(OPEN);
            }
            (None, None) => {}
        }
        let types = (
            self.find_type(given_home, &given),
            self.find_type(wanted_home, &wanted),
        );
        match types {
            (Some(one), Some(two)) => {
                let above = self.above(one);
                match above.iter().position(|&at| at == two) {
                    Some(distance) => Some(NEAR.saturating_sub(distance as u32).max(FAR)),
                    // A parent outside the project may be the type.
                    None => (above.iter().any(|&at| {
                        self.types[at].parents.iter().any(|parent| {
                            let (home, name) = self.meant(self.types[at].file, parent);
                            self.find_type(home, &name).is_none()
                                && !matches!(name.as_str(), "tobject" | "tinterfacedobject")
                        })
                    }) && self.types[two].parents.is_empty())
                    .then_some(OPEN),
                }
            }
            (Some(_), None) if basic(&wanted).is_some() => None,
            (None, Some(_)) if basic(&given).is_some() => None,
            _ => Some(OPEN),
        }
    }
}

/// `trow` of `array of trow`, `set of trow`, `class of trow` and `^trow`.
fn behind_kind(text: &str) -> &str {
    let mut rest = text;
    while let Some(next) = ["array of ", "set of ", "class of ", "^"]
        .iter()
        .find_map(|kind| rest.strip_prefix(kind))
    {
        rest = next;
    }
    rest
}

fn single(symbol: Option<u32>) -> Option<Outcome> {
    symbol.map(|symbol| {
        Outcome::Targets(
            smallvec::smallvec![(symbol, Confidence::Exact)],
            Confidence::Exact,
        )
    })
}

/// What a routine gives: a constructor an object of the type it is called on.
fn result(file: u32, routine: &Routine, owner: &str) -> Option<Place> {
    if routine.mark == "constructor" {
        return Some((file, owner.to_owned()));
    }
    (!routine.result.is_empty()).then(|| (file, routine.result.to_owned()))
}

/// `items` and `[]^` of `items[]^`; the marks of a type `tlist<a>[]` stand behind `>`.
fn split_marks(step: &str) -> (&str, &str) {
    let from = step.rfind('>').map_or(0, |at| at + 1);
    // `:^trow` and `:array of trow` start with their type.
    let from = from.max(step.len() - step.trim_start_matches([':', '^']).len());
    let at = step[from..]
        .find(['[', '^', '('])
        .map_or(step.len(), |at| from + at);
    step.split_at(at)
}

/// Replaces the names of type parameters: `array of t` with `t` as `tfoo`.
fn substitute(text: &str, names: &[&str], values: &[&str]) -> String {
    if names.is_empty() || names.len() != values.len() {
        return text.to_owned();
    }
    let mut filled = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest
            .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        let (word, behind) = rest.split_at(end);
        let value = names.iter().position(|name| *name == word);
        filled.push_str(value.map_or(word, |at| values[at]));
        let next = behind.chars().next().map_or(0, char::len_utf8);
        filled.push_str(&behind[..next]);
        rest = &behind[next..];
    }
    filled
}

fn basic_fit(given: Basic, wanted: Basic) -> Option<u32> {
    if given == wanted {
        return Some(SAME);
    }
    Some(match (given, wanted) {
        (Basic::Integer(_), Basic::Integer(_)) => NEAR,
        (Basic::Float(_), Basic::Float(_)) | (Basic::Text(_), Basic::Text(_)) => NEAR,
        (Basic::Integer(_), Basic::Float(_)) | (Basic::Char, Basic::Text(_)) => FAR,
        (_, Basic::Variant) | (Basic::Variant, _) => OPEN,
        _ => return None,
    })
}

/// How a number, text or `nil` fits a type.
fn literal_fit(literal: &str, wanted: &str) -> Option<u32> {
    let kind = basic(wanted);
    match (literal, kind) {
        ("integer", Some(Basic::Integer("int32"))) => Some(NEAR + 2),
        ("integer", Some(Basic::Integer("int64"))) => Some(NEAR + 1),
        ("integer", Some(Basic::Integer(_))) => Some(NEAR),
        ("integer" | "float" | "number", Some(Basic::Float(_))) => Some(FAR),
        ("number", Some(Basic::Integer(_))) => Some(FAR),
        ("string", Some(Basic::Text("string"))) | ("char", Some(Basic::Char)) => Some(NEAR + 1),
        ("string", Some(Basic::Text(_))) => Some(NEAR),
        ("char", Some(Basic::Text(_))) => Some(FAR),
        ("nil" | "pointer", Some(Basic::Pointer)) => Some(NEAR),
        ("string" | "char", Some(Basic::Pointer)) if wanted.contains("char") => Some(FAR),
        (_, Some(Basic::Variant)) => Some(OPEN),
        (_, Some(_)) => None,
        ("nil" | "pointer", None) => Some(OPEN),
        // `PChar` takes a text; no class, array or pointer takes a number.
        ("string" | "char", None) => Some(OPEN),
        (_, None) => {
            let other = wanted.starts_with("array of ")
                || wanted.starts_with('^')
                || wanted.starts_with("function:");
            (!other).then_some(OPEN)
        }
    }
}
