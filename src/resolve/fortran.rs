//! The procedure that a Fortran call runs. `list%add(1)` is a binding of the type of `list` or of
//! a type it extends, a generic name stands for the one specific procedure that takes the
//! arguments by type, kind and rank. Names are visible through `use` with its `only` lists and
//! renames; case never matters (`src/extract/fortran_values.rs` reads the declarations).

use super::*;

/// More procedures than an answer names.
const PROCEDURES: usize = 4;

/// The declarations of all Fortran files.
#[derive(Default)]
pub(super) struct Fortran<'a> {
    files: HashMap<u32, Declarations<'a>>,
    modules: HashMap<&'a str, u32>,
    /// Files of the submodules per parent.
    submodules: HashMap<&'a str, Ids>,
    /// The file and place of the procedures outside of modules and programs.
    externals: HashMap<&'a str, smallvec::SmallVec<[(u32, usize); 1]>>,
}

#[derive(Default)]
struct Declarations<'a> {
    uses: Vec<Use<'a>>,
    types: HashMap<&'a str, Type<'a>>,
    /// Specific procedures of a generic interface.
    interfaces: HashMap<&'a str, Vec<&'a str>>,
    variables: HashMap<&'a str, &'a str>,
    procedures: HashMap<&'a str, Vec<Procedure<'a>>>,
}

struct Use<'a> {
    module: &'a str,
    /// Only the names of the list are visible.
    only: bool,
    /// The name here and the name in the module.
    names: Vec<(&'a str, &'a str)>,
}

#[derive(Default)]
struct Type<'a> {
    parent: &'a str,
    /// The procedure and whether it leaves out the object.
    bindings: HashMap<&'a str, (&'a str, bool)>,
    generics: HashMap<&'a str, Vec<&'a str>>,
    components: HashMap<&'a str, &'a str>,
}

struct Procedure<'a> {
    symbol: u32,
    declared: bool,
    /// Its interface stands for a procedure outside of modules.
    external: bool,
    /// The names of the arguments with their form.
    arguments: Vec<(&'a str, &'a str)>,
}

/// A procedure that a call may run and whether the object is its first argument.
type Candidate<'t, 'a> = (&'t Procedure<'a>, bool);

/// `real:wp:1`
#[derive(Clone, Copy)]
struct Form<'t> {
    base: &'t str,
    kind: &'t str,
    rank: &'t str,
}

impl<'t> Form<'t> {
    fn read(text: &'t str) -> Option<Self> {
        // The mark of an optional argument stands behind the rank.
        let text = text
            .strip_suffix('?')
            .filter(|text| !text.ends_with(':'))
            .unwrap_or(text);
        let mut parts = text.splitn(3, ':');
        Some(Self {
            base: parts.next().filter(|base| !base.is_empty())?,
            kind: parts.next()?,
            rank: parts.next()?,
        })
    }
}

/// The parts of a line behind its mark.
fn fields(line: &str) -> (&str, [&str; 4]) {
    let mut parts = line.split('\t');
    let mark = parts.next().unwrap_or_default();
    (
        mark,
        std::array::from_fn(|_| parts.next().unwrap_or_default()),
    )
}

fn list(text: &str) -> impl Iterator<Item = &str> {
    text.split(',').filter(|part| !part.is_empty())
}

impl<'a> Index<'a> {
    fn fortran(&self) -> &Fortran<'a> {
        self.fortran.get_or_init(|| {
            let mut fortran = Fortran::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) != Some(FileType::Fortran) {
                    continue;
                }
                let Some(facts) = self.facts(file) else {
                    continue;
                };
                let declarations = facts
                    .source_identity(SourceIdentityKind::FortranDeclarations, 0)
                    .unwrap_or_default();
                let mut found = Declarations::default();
                for line in declarations.lines() {
                    let (mark, [first, second, third, fourth]) = fields(line);
                    match mark {
                        "M" => {
                            fortran.modules.entry(first).or_insert(file);
                        }
                        "S" => fortran.submodules.entry(first).or_default().push(file),
                        "U" => found.uses.push(Use {
                            module: first,
                            only: second == "only",
                            names: list(third)
                                .map(|name| name.split_once('=').unwrap_or((name, name)))
                                .collect(),
                        }),
                        "T" => found.types.entry(first).or_default().parent = second,
                        "B" => {
                            found
                                .types
                                .entry(first)
                                .or_default()
                                .bindings
                                .insert(second, (third, fourth == "nopass"));
                        }
                        "G" => found
                            .types
                            .entry(first)
                            .or_default()
                            .generics
                            .entry(second)
                            .or_default()
                            .extend(list(third)),
                        "F" => {
                            found
                                .types
                                .entry(first)
                                .or_default()
                                .components
                                .insert(second, third);
                        }
                        "I" => found
                            .interfaces
                            .entry(first)
                            .or_default()
                            .extend(list(second)),
                        "V" => {
                            found.variables.insert(first, second);
                        }
                        "P" => {
                            let line = first.parse().unwrap_or(0);
                            let symbol = facts.symbols.iter().position(|symbol| {
                                symbol.line == line
                                    && symbol.kind().is_callable()
                                    && symbol.name.eq_ignore_ascii_case(second)
                            });
                            let Some(symbol) = symbol else {
                                continue;
                            };
                            let same = found.procedures.entry(second).or_default();
                            if third.is_empty() && facts.symbols[symbol].parent.is_none() {
                                let places = fortran.externals.entry(second).or_default();
                                places.push((file, same.len()));
                            }
                            same.push(Procedure {
                                symbol: self.base[file as usize] + symbol as u32,
                                declared: !third.is_empty(),
                                external: third == "external",
                                arguments: list(fourth)
                                    .filter_map(|argument| argument.split_once('='))
                                    .collect(),
                            });
                        }
                        _ => {}
                    }
                }
                fortran.files.insert(file, found);
            }
            fortran
        })
    }

    /// What a call names, as far as the declarations tell it.
    pub(super) fn fortran_call(
        &self,
        file: u32,
        reference: &Ref,
        line: &str,
        outcome: &Outcome,
    ) -> Option<Outcome> {
        let (receiver, arguments) = line.split_once('\t').unwrap_or((line, ""));
        if receiver == "!" {
            return Some(Outcome::External);
        }
        let fortran = self.fortran();
        let name = reference.name.to_ascii_lowercase();
        let arguments: Vec<&str> = list(arguments).collect();
        if !receiver.is_empty() {
            let (home, owner) = fortran.receiver(file, receiver)?;
            return self.fortran_binding(fortran, home, owner, &name, &arguments);
        }
        // Every visible module may add procedures to a generic name.
        let generic: Vec<(u32, &str)> = fortran
            .every(file, &name, |declarations, name| {
                declarations.interfaces.contains_key(name)
            })
            .collect();
        if let Some(&(home, name)) = generic.first() {
            let candidates: Vec<Candidate> = generic
                .iter()
                .flat_map(|&(home, name)| {
                    fortran.files[&home].interfaces[name]
                        .iter()
                        .filter_map(move |specific| fortran.procedure(home, specific))
                })
                .map(|procedure| (procedure, false))
                .collect();
            return self
                .fortran_specific(fortran, file, &candidates, &arguments)
                .or_else(|| self.fortran_symbol(home, NONE, name));
        }
        if let Some(procedure) = fortran.procedure(file, &name) {
            return Some(exact(procedure.symbol));
        }
        // `use lists, only: list` hides every other name of the module.
        let hidden = matches!(outcome, Outcome::Targets(targets, _) if targets
        .iter()
        .all(|&(target, _)| {
            self.symbols.get(target as usize).is_some_and(|symbol| {
                symbol.file != file && symbol.parent != NONE && symbol.kind.is_callable()
            })
        }));
        hidden.then_some(Outcome::External)
    }

    /// The procedure behind `list%add(..)`.
    fn fortran_binding(
        &self,
        fortran: &Fortran<'a>,
        home: u32,
        owner: &str,
        name: &str,
        arguments: &[&str],
    ) -> Option<Outcome> {
        let mut generic: Vec<(u32, &str, &str)> = Vec::new();
        let mut first = None;
        for (file, owner) in fortran.ancestry(home, owner) {
            let declared = &fortran.files[&file].types[owner];
            if let Some(&(target, _)) = declared.bindings.get(name) {
                return match fortran.procedure(file, target) {
                    Some(procedure) => Some(exact(procedure.symbol)),
                    None => self.fortran_symbol(file, self.fortran_type(file, owner)?, name),
                };
            }
            if let Some(bindings) = declared.generics.get(name) {
                first = first.or(Some((file, owner)));
                generic.extend(bindings.iter().map(|binding| (file, owner, *binding)));
            }
        }
        let (file, owner) = first?;
        let candidates: Vec<Candidate> = generic
            .iter()
            .filter_map(|&(file, owner, binding)| {
                fortran.ancestry(file, owner).find_map(|(file, owner)| {
                    let &(target, nopass) =
                        fortran.files[&file].types[owner].bindings.get(binding)?;
                    Some((fortran.procedure(file, target)?, !nopass))
                })
            })
            .collect();
        self.fortran_specific(fortran, home, &candidates, arguments)
            .or_else(|| self.fortran_symbol(file, self.fortran_type(file, owner)?, name))
    }

    /// The candidates that take the arguments: one is certain, a few are possible.
    fn fortran_specific(
        &self,
        fortran: &Fortran<'a>,
        file: u32,
        candidates: &[Candidate<'_, 'a>],
        arguments: &[&str],
    ) -> Option<Outcome> {
        let mut possible: Vec<u32> = Vec::new();
        let mut same: Vec<u32> = Vec::new();
        for &(procedure, passed) in candidates {
            let Some(certain) = fortran.takes(file, procedure, passed, arguments) else {
                continue;
            };
            if !possible.contains(&procedure.symbol) {
                possible.push(procedure.symbol);
                if certain {
                    same.push(procedure.symbol);
                }
            }
        }
        match (same.as_slice(), possible.as_slice()) {
            ([only], _) | (_, [only]) => Some(exact(*only)),
            (_, few) if (2..=PROCEDURES).contains(&few.len()) => Some(Outcome::Targets(
                few.iter()
                    .map(|&symbol| (symbol, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            )),
            _ => None,
        }
    }

    fn fortran_type(&self, file: u32, name: &str) -> Option<u32> {
        self.fortran_find_symbol(file, |symbol| {
            symbol.kind == SymKind::Struct && symbol.name.eq_ignore_ascii_case(name)
        })
    }

    /// The binding or interface itself, where its procedures do not tell which one runs.
    fn fortran_symbol(&self, file: u32, parent: u32, name: &str) -> Option<Outcome> {
        self.fortran_find_symbol(file, |symbol| {
            (parent == NONE || symbol.parent == parent) && symbol.name.eq_ignore_ascii_case(name)
        })
        .map(exact)
    }

    fn fortran_find_symbol(&self, file: u32, wanted: impl Fn(&GraphSymbol) -> bool) -> Option<u32> {
        let first = self.base[file as usize];
        let count = self.facts(file)?.symbols.len() as u32;
        (first..first + count).find(|&symbol| wanted(&self.symbols[symbol as usize]))
    }
}

fn exact(symbol: u32) -> Outcome {
    Outcome::Targets(
        smallvec::smallvec![(symbol, Confidence::Exact)],
        Confidence::Exact,
    )
}

impl<'a> Fortran<'a> {
    /// Where a name is declared as seen from a file, and its name there.
    fn find<'t>(
        &self,
        file: u32,
        name: &'t str,
        declares: impl Fn(&Declarations<'a>, &str) -> bool,
    ) -> Option<(u32, &'t str)>
    where
        'a: 't,
    {
        self.every(file, name, declares).next()
    }

    /// All visible declarations of a name, the nearest first.
    fn every<'s, 't>(
        &'s self,
        file: u32,
        name: &'t str,
        declares: impl Fn(&Declarations<'a>, &str) -> bool + 's,
    ) -> impl Iterator<Item = (u32, &'t str)> + 's
    where
        'a: 't,
        't: 's,
    {
        let mut pending: Vec<(u32, &'t str)> = vec![(file, name)];
        let mut next = 0;
        std::iter::from_fn(move || {
            loop {
                let &(file, name) = pending.get(next)?;
                next += 1;
                let Some(declarations) = self.files.get(&file) else {
                    continue;
                };
                for used in &declarations.uses {
                    let Some(&module) = self.modules.get(used.module) else {
                        continue;
                    };
                    let renamed = used.names.iter().find(|(local, _)| *local == name);
                    let there: &'t str = match renamed {
                        Some(&(_, there)) => there,
                        None if used.only => continue,
                        None => name,
                    };
                    if !pending.contains(&(module, there)) {
                        pending.push((module, there));
                    }
                }
                if declares(declarations, name) {
                    return Some((file, name));
                }
            }
        })
    }

    fn procedure(&self, file: u32, name: &str) -> Option<&Procedure<'a>> {
        let (home, name) = self.find(file, name, |declarations, name| {
            declarations.procedures.contains_key(name)
        })?;
        let found = &self.files[&home].procedures[name];
        if let Some(written) = found.iter().find(|procedure| !procedure.declared) {
            return Some(written);
        }
        // `module subroutine load(..)` of an interface is written in a submodule.
        let module = self
            .modules
            .iter()
            .find(|(_, file)| **file == home)
            .map(|(module, _)| *module);
        module
            .and_then(|module| self.submodules.get(module))
            .into_iter()
            .flatten()
            .filter_map(|file| self.files.get(file)?.procedures.get(name))
            .flatten()
            .find(|procedure| !procedure.declared)
            .or_else(|| {
                // The interface of an external procedure is written out where it is called.
                found.first().filter(|procedure| procedure.external)?;
                let [(file, place)] = self.externals.get(name)?.as_slice() else {
                    return None;
                };
                self.files.get(file)?.procedures.get(name)?.get(*place)
            })
            .or_else(|| found.first())
    }

    /// A type and the types it extends, each with its file.
    fn ancestry<'s>(
        &'s self,
        file: u32,
        name: &'s str,
    ) -> impl Iterator<Item = (u32, &'s str)> + 's {
        let step = move |(file, name): (u32, &'s str)| {
            self.find(file, name, |declarations, name| {
                declarations.types.contains_key(name)
            })
        };
        std::iter::successors(step((file, name)), move |&(file, name)| {
            let parent = self.files[&file].types[name].parent;
            (!parent.is_empty()).then(|| step((file, parent))).flatten()
        })
        .take(16)
    }

    /// The file and name of the type of `class:list:0%head%next` or `@logger`.
    fn receiver<'s>(&'s self, file: u32, path: &'s str) -> Option<(u32, &'s str)> {
        let mut parts = path.split('%');
        let first = parts.next()?;
        let (mut home, mut form) = match first.strip_prefix('@') {
            Some(name) => {
                let (home, name) = self.find(file, name, |declarations, name| {
                    declarations.variables.contains_key(name)
                })?;
                (home, self.files[&home].variables[name])
            }
            None => (file, first),
        };
        for part in parts {
            let (owner_file, component) =
                self.ancestry(home, type_name(form)?)
                    .find_map(|(file, owner)| {
                        Some((file, *self.files[&file].types[owner].components.get(part)?))
                    })?;
            (home, form) = (owner_file, component);
        }
        Some((home, type_name(form)?))
    }

    /// Whether a procedure takes the arguments, and whether every type is known to be the same.
    fn takes(
        &self,
        file: u32,
        procedure: &Procedure<'a>,
        passed: bool,
        arguments: &[&str],
    ) -> Option<bool> {
        let parameters = procedure.arguments.get(usize::from(passed)..)?;
        if procedure.arguments.iter().any(|(name, _)| *name == "...") {
            return Some(false);
        }
        let mut given = vec![false; parameters.len()];
        let mut certain = true;
        for (position, argument) in arguments.iter().enumerate() {
            let (at, form) = match argument.split_once('=') {
                Some((name, form)) => (
                    parameters.iter().position(|(other, _)| *other == name)?,
                    form,
                ),
                None => (position, *argument),
            };
            *given.get_mut(at)? = true;
            certain &= self.passes(file, form, parameters[at].1)?;
        }
        let left_out = parameters
            .iter()
            .zip(&given)
            .any(|((_, form), given)| !given && !form.ends_with('?'));
        (!left_out).then_some(certain)
    }

    /// Nothing if the argument cannot go to the parameter, else whether that is certain.
    fn passes(&self, file: u32, argument: &str, parameter: &str) -> Option<bool> {
        let resolved = argument.contains('%').then(|| {
            self.component(file, argument)
                .unwrap_or_else(|| "?".to_owned())
        });
        let argument = resolved.as_deref().unwrap_or(argument);
        let (Some(given), Some(wanted)) = (Form::read(argument), Form::read(parameter)) else {
            return Some(false);
        };
        let derived = |form: Form| matches!(form.base, "type" | "class");
        if given.rank != "?" && given.rank != wanted.rank {
            return None;
        }
        if derived(given) || derived(wanted) {
            if wanted.kind == "*" {
                return Some(false);
            }
            if !derived(given) || !derived(wanted) {
                return None;
            }
            if given.kind == wanted.kind {
                return Some(true);
            }
            let above = self
                .ancestry(file, given.kind)
                .any(|(_, name)| name == wanted.kind);
            // Another name may be a renamed type.
            let known = self.ancestry(file, given.kind).next().is_some();
            return (above || !known).then_some(false);
        }
        if given.base != wanted.base {
            return None;
        }
        Some(given.kind == wanted.kind && given.rank != "?")
    }

    /// The form of the component that `class:list:0%head` ends in; `%rows(1)` is a part of the
    /// rows with one dimension.
    fn component(&self, file: u32, path: &str) -> Option<String> {
        let (owner, part) = path.rsplit_once('%')?;
        let (part, index) = part.split_once('(').unwrap_or((part, ""));
        let (home, owner) = self.receiver(file, owner)?;
        let form = self
            .ancestry(home, owner)
            .find_map(|(file, owner)| self.files[&file].types[owner].components.get(part))?;
        Some(match (index.strip_suffix(')'), form.rsplit_once(':')) {
            (Some(kept), Some((base, rank))) if rank != "0" => format!("{base}:{kept}"),
            _ => (*form).to_owned(),
        })
    }
}

/// `list` of `class:list:0`.
fn type_name(form: &str) -> Option<&str> {
    let form = Form::read(form)?;
    matches!(form.base, "type" | "class").then_some(form.kind)
}
