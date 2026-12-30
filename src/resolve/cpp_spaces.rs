//! Classes of C++ with one name in several namespaces: `net::Config` and `gui::Config`. The other
//! passes compare plain names, so what is found for one of these is narrowed here by the namespace
//! that the text states, the one around the place, and `using`.

use super::{HashMap, HashSet, Ids, Index, Targets};
use crate::domain::facts::{FLAG_DECLARATION, Ref};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;

/// The classes of each name that stands in several namespaces, with their full names.
#[derive(Default)]
pub(super) struct Twins<'a> {
    named: HashMap<&'a str, Vec<(u32, String)>>,
    full: HashMap<u32, String>,
    names: HashSet<String>,
}

/// What a file states about namespaces.
#[derive(Default)]
pub(super) struct Spaces<'a> {
    /// `net::Config` with the lines on which it is written.
    pub named: Vec<(&'a str, Vec<u32>)>,
    /// `using namespace net` and `using net::Config` with their lines.
    pub used: Vec<Used<'a>>,
}

pub(super) struct Used<'a> {
    pub path: &'a str,
    pub whole: bool,
    pub first: u32,
    pub last: u32,
}

impl<'a> Index<'a> {
    /// The namespaces around a symbol: `net::detail`.
    fn cpp_space(&self, symbol: u32) -> String {
        self.namespaces(symbol).join("::")
    }

    /// The full name of a class: `net::Outer::Inner`.
    fn cpp_full_name(&self, class: u32) -> String {
        joined(&self.cpp_space(class), &self.type_chain_name(class))
    }

    /// Whether a method is written outside of its class with the whole name of it:
    /// `int gui::Config::size()` for the class `Config` of `namespace gui`.
    pub(super) fn cpp_defines(&self, class: u32, method: u32, owner: &str) -> bool {
        owner.contains("::") && joined(&self.cpp_space(method), owner) == self.cpp_full_name(class)
    }

    /// The full names of the classes of a name, where they stand in several namespaces.
    fn cpp_twins(&self, name: &str) -> Option<&[(u32, String)]> {
        self.cpp_all_twins().named.get(name).map(Vec::as_slice)
    }

    fn cpp_all_twins(&self) -> &Twins<'a> {
        self.cpp_names.get_or_init(|| {
            let mut twins = Twins::default();
            for (&name, named) in self.types_by_name.iter().filter(|(_, all)| all.len() > 1) {
                let classes: Vec<(u32, String)> = named
                    .iter()
                    .copied()
                    .filter(|&class| {
                        let symbol = &self.symbols[class as usize];
                        self.file_type(symbol.file) == Some(FileType::Cpp)
                            && symbol.kind.is_type()
                            && symbol.flags & FLAG_DECLARATION == 0
                            && !self.is_local_class(class)
                    })
                    .map(|class| (class, self.cpp_full_name(class)))
                    .collect();
                if classes.iter().any(|(_, full)| *full != classes[0].1) {
                    twins.full.extend(classes.iter().cloned());
                    twins
                        .names
                        .extend(classes.iter().map(|(_, full)| full.clone()));
                    twins.named.insert(name, classes);
                }
            }
            twins
        })
    }

    /// Whether a method stands in a class of the same name in another namespace, told without
    /// reading any name.
    pub(super) fn cpp_of_twin(&self, class: u32, method: u32) -> bool {
        let parent = self.symbols[method as usize].parent;
        if parent == class
            || self.file_type(self.symbols[class as usize].file) != Some(FileType::Cpp)
        {
            return false;
        }
        let full = &self.cpp_all_twins().full;
        full.get(&parent)
            .zip(full.get(&class))
            .is_some_and(|(theirs, ours)| theirs != ours)
    }

    /// Leaves out methods that belong to a class of the same name in another namespace. One that
    /// the text gives to no class (`using namespace net; int Config::size()`) stays.
    pub(super) fn cpp_retain_space(&self, class: u32, methods: &mut Ids) {
        let symbol = &self.symbols[class as usize];
        if methods.is_empty() || self.file_type(symbol.file) != Some(FileType::Cpp) {
            return;
        }
        let twins = self.cpp_all_twins();
        let Some(own) = twins.full.get(&class) else {
            return;
        };
        methods.retain(|&mut method| {
            let parent = self.symbols[method as usize].parent;
            if parent == class {
                return true;
            }
            if let Some(full) = twins.full.get(&parent) {
                return full == own;
            }
            let full = joined(&self.cpp_space(method), &self.owner_name(method));
            full == *own || !twins.names.contains(&full)
        });
    }

    /// `net::Config` where a line of a file writes the class `name` once with its namespace, and
    /// several namespaces have one.
    pub(super) fn cpp_written(&self, file: u32, line: u32, name: &str) -> Option<&str> {
        if self.file_type(file) != Some(FileType::Cpp) || name.contains("::") {
            return None;
        }
        self.cpp_twins(name)?;
        let on_line = |(path, lines): &&(&str, Vec<u32>)| {
            last_name(path) == name && lines.binary_search(&line).is_ok()
        };
        let mut written = self.cpp_spaces(file).named.iter().filter(on_line);
        let (path, _) = written.next()?;
        written.next().is_none().then_some(*path)
    }

    /// `Config config;` makes the class that the name means there.
    pub(super) fn cpp_retain_made(
        &self,
        file: u32,
        reference: &Ref,
        targets: &mut Targets,
        confidence: Confidence,
    ) {
        let is_type = |&(target, _): &(u32, Confidence)| {
            self.symbols[target as usize].kind.is_type()
                && self.symbols[target as usize].name == reference.name
        };
        if self.file_type(file) != Some(FileType::Cpp) || !targets.iter().all(is_type) {
            return;
        }
        let mut classes: Ids = targets.iter().map(|&(target, _)| target).collect();
        let before = classes.clone();
        self.cpp_retain_visible(file, reference.scope, &reference.name, &mut classes);
        if classes != before {
            *targets = classes
                .into_iter()
                .map(|class| (class, confidence))
                .collect();
        }
    }

    /// Leaves the classes that the plain name `name` means at a place: of the nearest namespace
    /// around it, else by `using`.
    pub(super) fn cpp_retain_visible(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
        classes: &mut Ids,
    ) {
        if classes.is_empty() || name.contains("::") || self.file_type(file) != Some(FileType::Cpp)
        {
            return;
        }
        let Some(twins) = self.cpp_twins(name) else {
            return;
        };
        // The lookup ends with the first header that has a class of the name; the others count too.
        let seen = |class: u32| {
            let home = self.symbols[class as usize].file;
            home == file
                || self.file_imports.get(file as usize).is_some_and(|imports| {
                    let module = self.module_of(home);
                    imports.globs.contains(&module) || imports.modules.contains(&module)
                })
        };
        let known: HashSet<u32> = classes.iter().copied().collect();
        let mut keep = |means: &dyn Fn(&str) -> bool| {
            let named = twins.iter().filter(|(_, full)| means(full));
            let (mut found, others): (Ids, Ids) = named
                .map(|&(class, _)| class)
                .partition(|class| known.contains(class));
            if found.is_empty() {
                found = others.into_iter().filter(|&class| seen(class)).collect();
            }
            let any = !found.is_empty();
            if any {
                *classes = found;
            }
            any
        };
        let spaces = self.cpp_spaces(file);
        let place = scope.map(|scope| scope + self.base[file as usize]);
        let around = place.map_or_else(String::new, |place| {
            let own = &self.symbols[place as usize];
            if own.kind.is_type() {
                self.cpp_full_name(place)
            } else {
                // A method sees the classes in its own one too.
                let owner = self.owner_name(place);
                let space = self.cpp_space(place);
                match owner.as_ref() {
                    "" => space,
                    owner => joined(&space, owner),
                }
            }
        });
        let mut around = around.as_str();
        while !around.is_empty() {
            if keep(&|full| *full == joined(around, name)) {
                return;
            }
            around = around.rsplit_once("::").map_or("", |(outer, _)| outer);
        }
        // A class outside of every namespace would make a name behind `using` ambiguous.
        let lines = place.map_or((u32::MAX, u32::MAX), |place| {
            let symbol = &self.symbols[place as usize];
            (symbol.line, symbol.end_line)
        });
        let used = |full: &str| {
            spaces.used.iter().any(|used| {
                used.first <= lines.1
                    && lines.0 <= used.last
                    && if used.whole {
                        ends_with_path(full, &joined(used.path, name))
                    } else {
                        last_name(used.path) == name && ends_with_path(full, used.path)
                    }
            })
        };
        if !keep(&used) {
            keep(&|full| full == name);
        }
    }
}

fn joined(space: &str, name: &str) -> String {
    if space.is_empty() {
        name.to_owned()
    } else {
        format!("{space}::{name}")
    }
}

fn last_name(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

/// Whether `shop::net::Config` ends with the written `net::Config`.
fn ends_with_path(full: &str, path: &str) -> bool {
    full.strip_suffix(path)
        .is_some_and(|before| before.is_empty() || before.ends_with("::"))
}
