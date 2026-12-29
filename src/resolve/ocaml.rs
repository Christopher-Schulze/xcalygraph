//! Values of OCaml modules. `src/extract/ocaml_scopes.rs` notes for every use which opened modules
//! come first and what stands behind them; here the modules of other files are known, with what
//! they include, name again or make with a functor.

use super::*;

/// Opens, includes and aliases that lead to each other; longer chains are a cycle.
const CHAIN: usize = 24;

/// Modules that every program has. A file of that name counts beside the use only.
const STANDARD: [&str; 40] = [
    "Arg",
    "Array",
    "ArrayLabels",
    "Atomic",
    "Bool",
    "Buffer",
    "Bytes",
    "Char",
    "Complex",
    "Condition",
    "Digest",
    "Domain",
    "Either",
    "Filename",
    "Float",
    "Format",
    "Fun",
    "Gc",
    "Hashtbl",
    "In_channel",
    "Int",
    "Int32",
    "Int64",
    "Lazy",
    "Lexing",
    "List",
    "Map",
    "Mutex",
    "Option",
    "Out_channel",
    "Printexc",
    "Printf",
    "Queue",
    "Random",
    "Result",
    "Seq",
    "Set",
    "Stack",
    "String",
    "Sys",
];

/// The modules of all OCaml files.
#[derive(Default)]
pub(super) struct Ocaml<'a> {
    files: HashMap<u32, Unit<'a>>,
    /// Files by the name of their module.
    units: HashMap<String, Ids>,
    folders: HashMap<u32, String>,
}

#[derive(Default)]
struct Unit<'a> {
    /// What each module of the file defines, in the order of the file.
    items: HashMap<Option<u32>, Vec<Item<'a>>>,
    /// Per `open`: the environment around it and the opened module.
    environments: Vec<(usize, &'a str)>,
}

enum Item<'a> {
    /// Its symbols, several where the build chooses between definitions.
    Value(&'a str, &'a str),
    Module(&'a str, u32),
    Alias(&'a str, &'a str),
    Include(&'a str),
}

/// A file or a module in it.
type Module = (u32, Option<u32>);

/// `from>to|base|path`
fn parts(reference: &str) -> Option<(usize, usize, &str, &str)> {
    let mut parts = reference.splitn(3, '|');
    let (from, to) = parts.next()?.split_once('>')?;
    Some((
        from.parse().ok()?,
        to.parse().ok()?,
        parts.next()?,
        parts.next()?,
    ))
}

impl<'a> Index<'a> {
    fn ocaml(&self) -> &Ocaml<'a> {
        self.ocaml.get_or_init(|| {
            let mut ocaml = Ocaml::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) != Some(FileType::OCaml) {
                    continue;
                }
                let Some(facts) = self.facts(file) else {
                    continue;
                };
                let path = &self.input.files[file as usize].path;
                let implementation = path.ends_with(".ml");
                // An interface counts where its implementation is not in the tree.
                if implementation || !self.path_index.contains_key(path.trim_end_matches('i')) {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    let stem = name.split('.').next().unwrap_or(name);
                    ocaml
                        .units
                        .entry(modules::capitalize(stem))
                        .or_default()
                        .push(file);
                }
                let declarations = facts
                    .source_identity(SourceIdentityKind::OcamlDeclarations, 0)
                    .unwrap_or_default();
                let mut unit = Unit {
                    environments: vec![(0, "")],
                    ..Unit::default()
                };
                for line in declarations.lines() {
                    let mut fields = line.split('\t');
                    let mark = fields.next().unwrap_or_default();
                    let first = fields.next().unwrap_or_default();
                    let second = fields.next().unwrap_or_default();
                    let third = fields.next().unwrap_or_default();
                    if mark == "E" {
                        unit.environments.push((second.parse().unwrap_or(0), third));
                        continue;
                    }
                    let owner = first.strip_prefix('#').and_then(|at| at.parse().ok());
                    let item = match (mark, third.parse()) {
                        ("V", _) => Item::Value(second, third),
                        ("M", Ok(symbol)) => Item::Module(second, symbol),
                        ("A", _) => Item::Alias(second, third),
                        ("I", _) => Item::Include(second),
                        _ => continue,
                    };
                    unit.items.entry(owner).or_default().push(item);
                }
                ocaml
                    .folders
                    .insert(file, modules::parent_dir(path).to_owned());
                ocaml.files.insert(file, unit);
            }
            ocaml
        })
    }

    /// The definition that a use names; external if it is none of the project.
    pub(super) fn ocaml_value(&self, file: u32, reference: &Ref, line: &str) -> Option<Outcome> {
        let ocaml = self.ocaml();
        let (from, to, base, path) = parts(line)?;
        let name = reference
            .name
            .trim_start_matches('(')
            .trim_end_matches(')')
            .trim();
        let found = if path.is_empty() {
            ocaml
                .opened(file, from, to, 0)
                .find_map(|module| ocaml.value(module, name, 0))
                .or_else(|| Some((file, base.strip_prefix('#')?)))
        } else {
            ocaml
                .module(file, line, 0)
                .and_then(|module| ocaml.value(module, name, 0))
        };
        Some(match found {
            Some((home, symbols)) => {
                let confidence = if symbols.contains(',') {
                    Confidence::Inferred
                } else {
                    Confidence::Exact
                };
                let base = self.base[home as usize];
                let targets = symbols.split(',').filter_map(|symbol| {
                    let local: u32 = symbol.parse().ok()?;
                    Some((base + local, confidence))
                });
                Outcome::Targets(targets.collect(), confidence)
            }
            None => Outcome::External,
        })
    }
}

impl<'a> Ocaml<'a> {
    /// The modules opened between two environments, the last one first.
    fn opened<'s>(
        &'s self,
        file: u32,
        from: usize,
        to: usize,
        depth: usize,
    ) -> impl Iterator<Item = Module> + 's {
        let environments = self
            .files
            .get(&file)
            .map_or(&[][..], |unit| &unit.environments);
        let mut at = from;
        std::iter::from_fn(move || {
            while at != to && at != 0 {
                let &(parent, reference) = environments.get(at)?;
                // An environment stands behind the one it is made in.
                at = parent.min(at - 1);
                if let Some(module) = self.module(file, reference, depth + 1) {
                    return Some(module);
                }
            }
            None
        })
    }

    fn module(&self, file: u32, reference: &str, depth: usize) -> Option<Module> {
        if depth > CHAIN {
            return None;
        }
        let (from, to, base, path) = parts(reference)?;
        let mut names = path.split('.');
        let head = names.next()?;
        let opened = self
            .opened(file, from, to, depth)
            .find_map(|module| self.nested(module, head, depth + 1));
        let mut module = match opened {
            Some(module) => module,
            None if base == "/" => match self.unit(file, head) {
                Some(unit) => (unit, None),
                // `Library.Module` where dune makes the library module.
                None if !STANDARD.contains(&head) && head != "Stdlib" => {
                    (self.unit(file, names.next()?)?, None)
                }
                None => return None,
            },
            None => (file, Some(base.strip_prefix('#')?.parse().ok()?)),
        };
        for name in names {
            module = self.nested(module, name, depth + 1)?;
        }
        Some(module)
    }

    /// The file of a module: beside the use, else the only one of that name.
    fn unit(&self, file: u32, name: &str) -> Option<u32> {
        let files = self.units.get(name)?;
        let folder = self.folder(file);
        files
            .iter()
            .copied()
            .find(|&other| other != file && self.folder(other) == folder)
            .or_else(|| match files.as_slice() {
                [only] if *only != file && !STANDARD.contains(&name) => Some(*only),
                _ => None,
            })
    }

    fn folder(&self, file: u32) -> Option<&str> {
        self.folders.get(&file).map(String::as_str)
    }

    fn items(&self, (file, owner): Module) -> &[Item<'a>] {
        self.files
            .get(&file)
            .and_then(|unit| unit.items.get(&owner))
            .map_or(&[], Vec::as_slice)
    }

    fn nested(&self, module: Module, name: &str, depth: usize) -> Option<Module> {
        if depth > CHAIN {
            return None;
        }
        self.items(module).iter().rev().find_map(|item| match item {
            Item::Module(other, symbol) if *other == name => Some((module.0, Some(*symbol))),
            Item::Alias(other, reference) if *other == name => {
                self.module(module.0, reference, depth + 1)
            }
            Item::Include(reference) => {
                let included = self.module(module.0, reference, depth + 1)?;
                self.nested(included, name, depth + 1)
            }
            _ => None,
        })
    }

    /// The file and symbols of a value of a module, the last definition first.
    fn value(&self, module: Module, name: &str, depth: usize) -> Option<(u32, &'a str)> {
        if depth > CHAIN {
            return None;
        }
        self.items(module).iter().rev().find_map(|item| match item {
            Item::Value(other, symbols) if *other == name => Some((module.0, *symbols)),
            Item::Include(reference) => {
                let included = self.module(module.0, reference, depth + 1)?;
                self.value(included, name, depth + 1)
            }
            _ => None,
        })
    }
}
