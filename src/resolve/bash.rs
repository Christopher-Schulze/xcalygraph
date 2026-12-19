//! Bash `source` imports and functions called through a command wrapper.

use super::{Ids, Imports, Index, Outcome, modules, normalize_path};
use crate::domain::facts::{self, NO_ARITY, Ref};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;

/// Files one script can see through nested `source` commands.
const MAX_SOURCED_FILES: usize = 64;

impl Index<'_> {
    /// Sourced files and what they source themselves. Bash keeps the last definition of a name, so
    /// later and outer files come first. A path below an unknown directory names the single file
    /// of the root with that end; its functions are inferred.
    pub(super) fn bash_imports(&self, file: u32, imports: &mut Imports) {
        let mut inferred: Ids = Ids::new();
        let mut seen: Ids = smallvec::smallvec![file];
        // (file, whether its path is proven, whether `file` itself sources it)
        let mut pending: Vec<(u32, bool, bool)> = vec![(file, true, false)];
        while let Some((current, proven, direct)) = pending.pop() {
            if current != file {
                let module = self.module_of(current);
                if proven {
                    imports.globs.push(module);
                }
                imports.modules.push(module);
                if direct && proven {
                    imports.files.push((file, current));
                } else if direct {
                    inferred.push(current);
                }
            }
            let Some(facts) = self.facts(current) else {
                continue;
            };
            for import in &facts.imports {
                let Some((target, certain)) = self.sourced_file(current, &import.spec) else {
                    continue;
                };
                if seen.len() < MAX_SOURCED_FILES && !seen.contains(&target) {
                    seen.push(target);
                    pending.push((target, proven && certain, current == file));
                }
            }
        }
        if !inferred.is_empty() {
            imports.inferred_files = Some(Box::new(inferred));
        }
    }

    /// File a `source` path names, and whether the path proves it.
    fn sourced_file(&self, file: u32, spec: &str) -> Option<(u32, bool)> {
        let shell = |&target: &u32| self.file_type(target) == Some(FileType::Bash);
        if let Some(tail) = spec.strip_prefix(facts::COMPUTED_SOURCE) {
            return self
                .include_by_suffix(false, tail)
                .filter(shell)
                .map(|target| (target, false));
        }
        let dir = modules::parent_dir(&self.input.files[file as usize].path);
        let beside = if dir.is_empty() {
            spec.to_owned()
        } else {
            format!("{dir}/{spec}")
        };
        [beside.as_str(), spec]
            .iter()
            .find_map(|path| self.path_index.get(normalize_path(path).as_str()).copied())
            .filter(shell)
            .map(|target| (target, true))
    }

    /// A function named as an argument of `command` is called when that command runs its
    /// argument: Bats `run`, or a function of the sources that executes it.
    pub(super) fn bash_argument(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        command: &str,
    ) -> Outcome {
        let mut lookup = reference.clone();
        lookup.qualifier = None;
        lookup.arity = NO_ARITY;
        // A space separates the wrapper name from a verified dispatch role.
        // A user definition always wins, with its original argument positions.
        let (wrapper, role) = command.split_once(' ').unwrap_or((command, ""));
        lookup.name = wrapper.into();
        let runs = match self.resolve_plain(file, imports, &lookup, false, false, false) {
            Outcome::Targets(targets, _)
                if usize::from(reference.arity) < facts::BASH_WRAPPED_POSITIONS =>
            {
                let flag = facts::bash_wrapper_flag(usize::from(reference.arity));
                targets.iter().any(|&(target, _)| {
                    let flags = self.symbols[target as usize].flags;
                    if flags & flag != 0 {
                        return true;
                    }
                    if reference.arity != 0
                        || flags & facts::FLAG_BASH_RUN_FORWARD == 0
                        || !crate::domain::role::is_test_path(
                            FileType::Bash,
                            &self.input.files[file as usize].path,
                        )
                    {
                        return false;
                    }
                    lookup.name = "run".into();
                    matches!(
                        self.resolve_plain(file, imports, &lookup, false, false, false),
                        Outcome::Unresolved
                    )
                })
            }
            Outcome::Unresolved if (wrapper, role) == ("eval", "program") => true,
            Outcome::Unresolved
                if !role.is_empty()
                    && crate::domain::role::is_test_path(
                        FileType::Bash,
                        &self.input.files[file as usize].path,
                    ) =>
            {
                match (wrapper, role) {
                    ("run", "command") | ("bats_pipe", "stage") => true,
                    ("run", "bats_pipe") => {
                        lookup.name = "bats_pipe".into();
                        matches!(
                            self.resolve_plain(file, imports, &lookup, false, false, false),
                            Outcome::Unresolved
                        )
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !runs {
            return Outcome::External;
        }
        lookup.name = reference.name;
        match self.resolve_plain(file, imports, &lookup, false, false, false) {
            Outcome::Targets(targets, _) => Outcome::Targets(
                targets
                    .into_iter()
                    .map(|(target, _)| (target, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
            _ => Outcome::External,
        }
    }
}
