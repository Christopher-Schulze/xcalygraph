//! Which .NET project sees which: a type of another project is visible only through a
//! `ProjectReference`, direct or by way of another project. Test projects of one solution often
//! repeat a helper class under the same namespace.

use super::js::normalize_in_root;
use super::jvm::is_dotnet;
use super::{Confidence, Ids, Index, Input, NONE, Outcome};
use crate::domain::hash::{FastMap, FastSet};

const PROJECTS: [&str; 3] = [".csproj", ".vbproj", ".fsproj"];

#[derive(Default)]
pub(super) struct DotnetProjects {
    /// Project of each file; empty without a project file in the root.
    of_file: Vec<u32>,
    /// Projects that each project references, itself included; nothing where a path is computed.
    seen: Vec<Option<FastSet<u32>>>,
    /// Project files by path.
    ids: FastMap<Box<str>, u32>,
}

/// Whether a path names a .NET project file.
pub(super) fn is_project(path: &str) -> bool {
    PROJECTS.iter().any(|suffix| path.ends_with(suffix))
}

impl DotnetProjects {
    pub(super) fn new(input: &Input<'_>) -> Self {
        let mut ids: FastMap<&str, u32> = FastMap::default();
        let mut folders: FastMap<&str, u32> = FastMap::default();
        let mut members: Vec<&[String]> = Vec::new();
        for (record, surface) in input.files.iter().zip(input.surfaces) {
            if !is_project(&record.path) {
                continue;
            }
            let Some(manifest) = surface.as_ref().and_then(|s| s.manifest.as_ref()) else {
                continue;
            };
            let id = members.len() as u32;
            ids.insert(&record.path, id);
            members.push(&manifest.members);
            // Two projects in one folder share its files.
            folders
                .entry(folder(&record.path))
                .and_modify(|known| *known = NONE)
                .or_insert(id);
        }
        if members.is_empty() {
            return Self::default();
        }
        let direct: Vec<Option<Vec<u32>>> = {
            let mut paths: Vec<&str> = vec![""; members.len()];
            for (&path, &id) in &ids {
                paths[id as usize] = path;
            }
            members
                .iter()
                .zip(paths)
                .map(|(members, path)| {
                    members
                        .iter()
                        .map(|member| {
                            if member.contains(['$', '*', ';']) {
                                return None;
                            }
                            let target = normalize_in_root(folder(path), member);
                            // A reference out of the root names no project of it.
                            Some(target.and_then(|target| ids.get(target.as_str()).copied()))
                        })
                        .collect::<Option<Vec<_>>>()
                        .map(|found| found.into_iter().flatten().collect())
                })
                .collect()
        };
        let seen = (0..members.len() as u32)
            .map(|project| {
                let mut seen: FastSet<u32> = FastSet::default();
                let mut open = vec![project];
                while let Some(next) = open.pop() {
                    if seen.insert(next) {
                        open.extend(direct[next as usize].as_ref()?);
                    }
                }
                Some(seen)
            })
            .collect();
        let of_file = input
            .files
            .iter()
            .map(|record| {
                if !is_dotnet(record.file_type) {
                    return NONE;
                }
                let mut at = folder(&record.path);
                loop {
                    if let Some(&project) = folders.get(at) {
                        return project;
                    }
                    if at.is_empty() {
                        return NONE;
                    }
                    at = folder(at);
                }
            })
            .collect();
        let ids = ids.iter().map(|(&path, &id)| (path.into(), id)).collect();
        Self { of_file, seen, ids }
    }

    /// Whether a `global using` of a source or project file applies to a file.
    pub(super) fn shares_usings(&self, input: &Input<'_>, source: u32, file: u32) -> bool {
        let path = &input.files[source as usize].path;
        if is_project(path) {
            return self.of(file) != NONE
                && self.of(file) == self.ids.get(path.as_str()).copied().unwrap_or(NONE);
        }
        input.files[source as usize].file_type == input.files[file as usize].file_type
            && self.same(source, file)
    }

    fn of(&self, file: u32) -> u32 {
        self.of_file.get(file as usize).copied().unwrap_or(NONE)
    }

    /// Whether code of a file can name what another file declares.
    pub(super) fn sees(&self, file: u32, other: u32) -> bool {
        let (from, to) = (self.of(file), self.of(other));
        from == to
            || from == NONE
            || to == NONE
            || self.seen[from as usize]
                .as_ref()
                .is_none_or(|seen| seen.contains(&to))
    }

    pub(super) fn same(&self, file: u32, other: u32) -> bool {
        let (from, to) = (self.of(file), self.of(other));
        from == to || from == NONE || to == NONE
    }
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

impl Index<'_> {
    /// Keeps the symbols that the project of the file sees, and production code before tests
    /// for a caller that is no test. False where the project sees none of them.
    pub(super) fn retain_seen(&self, file: u32, symbols: &mut Ids) -> bool {
        let seen = |symbol: &u32| {
            self.symbols
                .get(*symbol as usize)
                .is_none_or(|symbol| self.dotnet_projects.sees(file, symbol.file))
        };
        if !symbols.iter().any(seen) {
            return symbols.is_empty();
        }
        symbols.retain(|symbol| seen(symbol));
        if symbols.len() > 1 {
            let own = |symbol: &u32| {
                self.symbols
                    .get(*symbol as usize)
                    .is_some_and(|symbol| self.dotnet_projects.same(file, symbol.file))
            };
            let test =
                |symbol: &u32| (*symbol as usize) < self.symbols.len() && self.is_test(*symbol);
            if symbols.iter().any(|symbol| !test(symbol)) && symbols.iter().any(test) {
                let near = symbols.iter().any(|symbol| test(symbol) && own(symbol));
                symbols.retain(|symbol| if near { own(symbol) } else { !test(symbol) });
            }
        }
        true
    }

    /// The same for the targets of a reference: what no project reference proves is inferred.
    pub(super) fn seen_targets(&self, file: u32, outcome: Outcome) -> Outcome {
        let Outcome::Targets(mut targets, confidence) = outcome else {
            return outcome;
        };
        let mut symbols: Ids = targets.iter().map(|&(symbol, _)| symbol).collect();
        if !self.retain_seen(file, &mut symbols) {
            for target in &mut targets {
                target.1 = Confidence::Inferred;
            }
            return Outcome::Targets(targets, Confidence::Inferred);
        }
        targets.retain(|(symbol, _)| symbols.contains(symbol));
        Outcome::Targets(targets, confidence)
    }
}
