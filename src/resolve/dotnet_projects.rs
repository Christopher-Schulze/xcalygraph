//! Which .NET project sees which: a type of another project is visible only through a
//! `ProjectReference`, direct or by way of another project. Test projects of one solution often
//! repeat a helper class under the same namespace.

use super::js::normalize_in_root;
use super::jvm::is_dotnet;
use super::{Confidence, Ids, Index, Input, NONE, Outcome};
use crate::domain::filetype::FileType;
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
    folders: FastSet<Box<str>>,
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
        Self {
            of_file,
            seen,
            ids,
            folders: folders.keys().map(|&at| at.into()).collect(),
        }
    }

    /// Whether a folder, written with its last slash, holds a project file.
    pub(super) fn has_project(&self, folder: &str) -> bool {
        self.folders.contains(folder.trim_end_matches('/'))
    }

    /// Folders, with their last slash, of the other projects that the project of a file sees.
    pub(super) fn referenced_folders(&self, file: u32) -> impl Iterator<Item = &str> {
        let own = self.of(file);
        let seen = self.seen.get(own as usize).and_then(Option::as_ref);
        let mut found: Vec<&str> = self
            .ids
            .iter()
            .filter(|&(_, id)| *id != own && seen.is_some_and(|seen| seen.contains(id)))
            .map(|(path, _)| &path[..path.rfind('/').map_or(0, |end| end + 1)])
            .collect();
        found.sort_unstable();
        found.into_iter()
    }

    /// Whether a `global using` of a source or project file applies to a file.
    pub(super) fn shares_usings(&self, input: &Input<'_>, source: u32, file: u32) -> bool {
        let path = &input.files[source as usize].path;
        if is_project(path) {
            return self.of(file) != NONE
                && self.of(file) == self.ids.get(path.as_str()).copied().unwrap_or(NONE);
        }
        let language = |file: u32| input.files[file as usize].file_type.map(FileType::family);
        let visual_basic =
            |file: u32| input.files[file as usize].file_type == Some(FileType::VbNet);
        language(source) == language(file)
            && visual_basic(source) == visual_basic(file)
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
        // Copies of one class in several projects; members of different classes are no copies.
        let owner = |symbol: &u32| {
            let symbol = self.symbols.get(*symbol as usize)?;
            let parent = self.symbols.get(symbol.parent as usize).unwrap_or(symbol);
            Some(parent.name)
        };
        let copies = symbols
            .windows(2)
            .all(|pair| owner(&pair[0]) == owner(&pair[1]));
        if symbols.len() > 1 && copies {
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
            // `using Shop.Pages` names a namespace of another project, too: a type of the name
            // that the project sees is the better guess.
            if let [(target, _)] = targets.as_slice()
                && let Some(symbol) = self.symbols.get(*target as usize)
                && symbol.kind.is_type()
            {
                let named = self.types_by_name.get(symbol.name.as_str());
                let mut seen = named.into_iter().flatten().copied().filter(|&other| {
                    self.dotnet_projects
                        .sees(file, self.symbols[other as usize].file)
                });
                if let Some(only) = seen.next()
                    && seen.next().is_none()
                {
                    targets[0].0 = only;
                }
            }
            for target in &mut targets {
                target.1 = Confidence::Inferred;
            }
            return Outcome::Targets(targets, Confidence::Inferred);
        }
        targets.retain(|(symbol, _)| symbols.contains(symbol));
        Outcome::Targets(targets, confidence)
    }
}
