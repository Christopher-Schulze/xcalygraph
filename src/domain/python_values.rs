//! What Python code assigns, returns and stores, as short expressions: the format that extraction
//! writes and resolution reads.
//!
//! `open().disk` keeps the source form without arguments. `<list[Disk]>` is an instance of an
//! annotated type, `[e]`, `{e}`, `{k:v}` and `(a,b)` are displays, `a|b` are alternatives, `?` is
//! unknown, `@self` and `@cls` are the receiver, `%disk` is what the pytest fixture `disk` gives,
//! `~e` is a generator of `e`, `&e` a coroutine, `^e` a function and
//! `*e` a context manager that gives `e`. Behind a value `!i` is an item, `!a` the awaited value,
//! `!e` and `!E` the target of `with` and `async with`, `!0` a part of an unpacked value, `!m0` the
//! first field for a pattern, `!__add__` what `e + other` gives. `!+<T>` is the value that a check
//! found to be a `T`, `!-<T>` what is left when it is none, `!c0_1` what the second parameter of a
//! function takes that is the first argument of `e`, `!kkey_0` the same for the argument `key`.
//! `row["disk"]` is also the path of what is assigned to it.
//! `#7` is the function 7 of the file.
//! `$7_row` is what the calls of the function 7 of the file hand over as its parameter `row`.

#[cfg(feature = "lang-python")]
use crate::domain::hash::FastMap;
use smallvec::SmallVec;

/// Longest recorded expression; a longer one is unknown.
#[cfg(feature = "lang-python")]
pub const LONGEST: usize = 400;

/// How a name got its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// `x: Disk`: what every value of the name is.
    Declared,
    Assigned,
    /// `isinstance(x, Disk)`: what the value is in this place.
    Narrowed,
    /// The variable of a lambda or comprehension, which no annotation outside of it describes.
    Own,
}

/// One value of a name or of a path such as `self.disk` inside a function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local<'a> {
    pub scope: Option<u32>,
    pub path: &'a str,
    /// Byte at which the names of the value are read.
    pub at: u32,
    /// Where it can be observed: the rest of its block, then what follows the statement around it.
    pub places: SmallVec<[(u32, u32); 2]>,
    pub origin: Origin,
    pub value: &'a str,
}

impl<'a> Local<'a> {
    #[cfg(feature = "lang-python")]
    pub fn write(&self, out: &mut String) {
        use std::fmt::Write;

        match self.scope {
            Some(scope) => {
                let _ = write!(out, "{scope}");
            }
            None => out.push('-'),
        }
        let origin = match self.origin {
            Origin::Declared => 'd',
            Origin::Assigned => 'a',
            Origin::Narrowed => 'n',
            Origin::Own => 'o',
        };
        let _ = write!(out, "\t{}\t{}\t{origin}", self.path, self.at);
        for (start, end) in &self.places {
            let _ = write!(out, "\t{start}-{end}");
        }
        let _ = writeln!(out, "\t{}", self.value);
    }

    fn read(line: &'a str) -> Option<Self> {
        let (rest, value) = line.rsplit_once('\t')?;
        let mut parts = rest.split('\t');
        let scope = match parts.next()? {
            "-" => None,
            scope => Some(scope.parse().ok()?),
        };
        let path = parts.next()?;
        let at = parts.next()?.parse().ok()?;
        let origin = match parts.next()? {
            "d" => Origin::Declared,
            "a" => Origin::Assigned,
            "n" => Origin::Narrowed,
            "o" => Origin::Own,
            _ => return None,
        };
        let places = parts
            .map(|place| {
                let (start, end) = place.split_once('-')?;
                Some((start.parse().ok()?, end.parse().ok()?))
            })
            .collect::<Option<_>>()?;
        Some(Self {
            scope,
            path,
            at,
            places,
            origin,
            value,
        })
    }

    fn start(&self) -> u32 {
        self.places.first().map_or(self.at, |place| place.0)
    }

    pub fn holds_at(&self, byte: u32) -> bool {
        self.places
            .iter()
            .any(|&(start, end)| start <= byte && byte < end)
    }

    /// Whether every way to `byte` passes this value.
    fn certain_at(&self, byte: u32) -> bool {
        self.places
            .first()
            .is_some_and(|&(start, end)| start <= byte && byte < end)
    }
}

/// Whether a value says nothing on its own: unknown, or a parameter that only calls tell.
pub fn is_open(value: &str) -> bool {
    value == "?" || value.starts_with('$')
}

/// Values of one name that are followed at one place.
const MOST_VALUES: usize = 8;

/// The values a name can have at a place.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Seen<'l> {
    /// Byte and expression of each value, the latest first.
    pub values: SmallVec<[(u32, &'l str); 2]>,
    pub declared: Option<(u32, &'l str)>,
    /// Another way to the place passes none of the values.
    pub open: bool,
    /// A check says what the value is here.
    pub narrowed: bool,
}

/// All values of the names of a file.
#[derive(Debug, Default)]
pub struct Locals<'a> {
    /// Sorted by scope, path and start.
    entries: Vec<Local<'a>>,
}

impl<'a> Locals<'a> {
    pub fn new(mut entries: Vec<Local<'a>>) -> Self {
        entries.sort_by(|a, b| (a.scope, a.path, a.start()).cmp(&(b.scope, b.path, b.start())));
        Self { entries }
    }

    pub fn read(text: &'a str) -> Self {
        Self::new(text.lines().filter_map(Local::read).collect())
    }

    #[cfg(feature = "lang-python")]
    pub fn entries(&self) -> &[Local<'a>] {
        &self.entries
    }

    fn named(&self, scope: Option<u32>, path: &str) -> &[Local<'a>] {
        let from = self
            .entries
            .partition_point(|local| (local.scope, local.path) < (scope, path));
        let count = self.entries[from..]
            .partition_point(|local| (local.scope, local.path) == (scope, path));
        &self.entries[from..from + count]
    }

    /// The values of `path` at `byte` of its own scope.
    pub fn at(&self, scope: Option<u32>, path: &str, byte: u32) -> Option<Seen<'a>> {
        Self::among(self.named(scope, path), byte)
    }

    pub fn binds(&self, scope: Option<u32>, name: &str) -> bool {
        !self.named(scope, name).is_empty()
    }

    /// Whether `name` gets a new value between `from` and `byte`: `Some(true)` on every way.
    pub fn renewed(&self, scope: Option<u32>, name: &str, from: u32, byte: u32) -> Option<bool> {
        let mut later = self.named(scope, name).iter().filter(|local| {
            matches!(local.origin, Origin::Assigned | Origin::Own)
                && local.start() > from
                && local.holds_at(byte)
        });
        let first = later.next()?;
        Some(first.certain_at(byte) || later.any(|local| local.certain_at(byte)))
    }

    /// Which entries each name has: for a file that asks for nearly all of them.
    #[cfg(feature = "lang-python")]
    pub fn runs(&self) -> FastMap<(Option<u32>, &'a str), std::ops::Range<usize>> {
        let mut runs = FastMap::default();
        let mut from = 0;
        for run in self
            .entries
            .chunk_by(|one, next| (one.scope, one.path) == (next.scope, next.path))
        {
            runs.insert((run[0].scope, run[0].path), from..from + run.len());
            from += run.len();
        }
        runs
    }

    /// The values at `byte` among all of one name.
    pub fn among(named: &[Local<'a>], byte: u32) -> Option<Seen<'a>> {
        let mut seen = Seen {
            open: true,
            ..Seen::default()
        };
        let mut own = false;
        for local in named.iter().rev() {
            if !local.holds_at(byte) {
                continue;
            }
            if seen.values.len() == MOST_VALUES {
                // So many branches prove nothing.
                seen.values.push((local.at, "?"));
                break;
            }
            match local.origin {
                Origin::Declared if !own => {
                    seen.declared.get_or_insert((local.at, local.value));
                }
                Origin::Declared => {}
                _ if !seen.open => {}
                Origin::Own => {
                    seen.values.push((local.at, local.value));
                    seen.open = false;
                    own = true;
                }
                Origin::Narrowed => {
                    if seen.values.is_empty() || local.certain_at(byte) {
                        seen.values.push((local.at, local.value));
                        seen.open = false;
                        seen.narrowed = true;
                    }
                }
                Origin::Assigned => {
                    seen.values.push((local.at, local.value));
                    seen.open = !local.certain_at(byte);
                }
            }
        }
        (!seen.values.is_empty() || seen.declared.is_some()).then_some(seen)
    }

    /// Whether `name` gets more than one value in its scope, or one that nothing is known of.
    pub fn several(&self, scope: Option<u32>, name: &str) -> bool {
        let mut assigned = self
            .named(scope, name)
            .iter()
            .filter(|local| matches!(local.origin, Origin::Assigned | Origin::Own));
        assigned.next().is_some_and(|first| {
            is_open(first.value) || first.origin == Origin::Own || assigned.next().is_some()
        })
    }

    /// Whether a check such as `isinstance` decides what `path` is at `byte`.
    pub fn narrowed(&self, scope: Option<u32>, path: &str, byte: u32) -> bool {
        self.named(scope, path)
            .iter()
            .any(|local| local.origin == Origin::Narrowed && local.certain_at(byte))
    }

    /// What `name` can be when a function inside `scope` reads it.
    pub fn captured(&self, scope: Option<u32>, name: &str) -> Option<Seen<'a>> {
        let mut seen = Seen::default();
        for local in self.named(scope, name) {
            match local.origin {
                Origin::Declared => {
                    seen.declared.get_or_insert((local.at, local.value));
                }
                Origin::Assigned => seen.values.push((local.at, local.value)),
                Origin::Narrowed | Origin::Own => {}
            }
        }
        (!seen.values.is_empty() || seen.declared.is_some()).then_some(seen)
    }
}

/// What a file states about itself for every other file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Statement<'a> {
    /// Result of the function with this index.
    Result(u32, &'a str),
    /// The function with this index is read like an attribute.
    Getter(u32),
    /// The function with this index is the pytest fixture of this name; whether it yields its value.
    Fixture(u32, &'a str, bool),
    /// What decorates the function with this index, the last one written first.
    Decorator(u32, &'a str),
    /// Annotated type of a parameter, in order.
    Parameter(u32, &'a str),
    Base(u32, &'a str),
    /// Attribute of the class with this index and whether its type is declared.
    Field(u32, &'a str, &'a str, bool),
    /// Variable of the module.
    Variable(&'a str, &'a str, bool),
    /// The names of `__all__`, each behind a comma, where the source lists them all.
    Exports(&'a str),
}

impl<'a> Statement<'a> {
    #[cfg(feature = "lang-python")]
    pub fn write(&self, out: &mut String) {
        use std::fmt::Write;

        let _ = match self {
            Self::Result(symbol, value) => writeln!(out, "r\t{symbol}\t{value}"),
            Self::Getter(symbol) => writeln!(out, "g\t{symbol}\t"),
            Self::Fixture(symbol, name, yields) => {
                let kind = if *yields { 'X' } else { 'x' };
                writeln!(out, "{kind}\t{symbol}\t{name}")
            }
            Self::Decorator(symbol, value) => writeln!(out, "d\t{symbol}\t{value}"),
            Self::Parameter(symbol, value) => writeln!(out, "p\t{symbol}\t{value}"),
            Self::Base(symbol, value) => writeln!(out, "b\t{symbol}\t{value}"),
            Self::Field(symbol, name, value, declared) => {
                let kind = if *declared { 'F' } else { 'f' };
                writeln!(out, "{kind}\t{symbol}\t{name}\t{value}")
            }
            Self::Variable(name, value, declared) => {
                let kind = if *declared { 'V' } else { 'v' };
                writeln!(out, "{kind}\t{name}\t{value}")
            }
            Self::Exports(names) => writeln!(out, "a\t\t{names}"),
        };
    }

    pub fn read(line: &'a str) -> Option<Self> {
        let (kind, rest) = line.split_once('\t')?;
        let (first, value) = rest.split_once('\t')?;
        Some(match kind {
            "r" => Self::Result(first.parse().ok()?, value),
            "g" => Self::Getter(first.parse().ok()?),
            "X" | "x" => Self::Fixture(first.parse().ok()?, value, kind == "X"),
            "d" => Self::Decorator(first.parse().ok()?, value),
            "p" => Self::Parameter(first.parse().ok()?, value),
            "b" => Self::Base(first.parse().ok()?, value),
            "F" | "f" => {
                let (name, value) = value.split_once('\t')?;
                Self::Field(first.parse().ok()?, name, value, kind == "F")
            }
            "V" | "v" => Self::Variable(first, value, kind == "V"),
            "a" => Self::Exports(value),
            _ => return None,
        })
    }
}

/// Parts of `text` between `separator` outside of brackets.
pub fn split(text: &str, separator: u8) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_i32;
    let mut from = 0;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'[' | b'(' | b'{' => depth += 1,
            b']' | b')' | b'}' => depth -= 1,
            _ if byte == separator && depth == 0 => {
                parts.push(&text[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    if from < text.len() {
        parts.push(&text[from..]);
    }
    parts
}
