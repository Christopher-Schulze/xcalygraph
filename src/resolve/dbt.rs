//! Names that dbt looks up (`src/extract/dbt.rs`): models, seeds and snapshots by `ref`, tables of
//! sources, and macros. A name counts in its project first, then in the packages below it.

use super::*;

/// Folders of a project with their name, longest path first.
pub(super) type Projects<'a> = Vec<(&'a str, Option<&'a str>)>;

impl<'a> Index<'a> {
    fn dbt_projects(&self) -> &Projects<'a> {
        self.dbt_projects.get_or_init(|| {
            let mut found: Projects<'a> = Vec::new();
            for (index, record) in self.input.files.iter().enumerate() {
                let path = record.path.as_str();
                if path.rsplit('/').next() == Some("dbt_project.yml") {
                    let manifest = self
                        .facts(index as u32)
                        .and_then(|facts| facts.manifest.as_ref());
                    let name = manifest.and_then(|manifest| manifest.module.as_deref());
                    found.push((modules::parent_dir(path), name));
                }
            }
            found.sort_by_key(|&(folder, _)| (std::cmp::Reverse(folder.len()), folder));
            found
        })
    }

    /// The project that a file belongs to, by its place in the list.
    fn dbt_project(&self, file: u32) -> Option<usize> {
        let path = self.input.files[file as usize].path.as_str();
        let holds = |folder: &str| {
            folder.is_empty()
                || path
                    .strip_prefix(folder)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        self.dbt_projects()
            .iter()
            .position(|&(folder, _)| holds(folder))
    }

    /// What `form` means by `name` in a file: a symbol, or the file of a seed.
    pub(super) fn dbt_name(&self, file: u32, form: &str, name: &str) -> Outcome {
        let Some(own) = self.dbt_project(file) else {
            return Outcome::External;
        };
        let (form, group) = form
            .split_once(':')
            .map_or((form, None), |(form, group)| (form, Some(group)));
        let sql = |id: &u32| {
            matches!(
                self.file_type(self.symbols[*id as usize].file),
                Some(FileType::Sql | FileType::Python)
            )
        };
        let kinds = |kind: SymKind| -> Ids {
            let named = self.by_name.get(name).into_iter().flatten().copied();
            named
                .filter(|id| sql(id) && self.symbols[*id as usize].kind == kind)
                .collect()
        };
        match form {
            "ref" => {
                let generated = |id: &u32| {
                    let signature = &self.symbols[*id as usize].signature;
                    signature.starts_with("model ") || signature.starts_with("snapshot ")
                };
                let found = kinds(SymKind::View).into_iter().filter(generated);
                let nodes = found.chain(self.dbt_seeds(name));
                match self.dbt_chosen(own, group, nodes) {
                    Outcome::Targets(targets, confidence) => Outcome::Targets(targets, confidence),
                    // `rows` with versions lies in `rows_v1.sql` and `rows_v2.sql`; YAML says which
                    // one is the latest.
                    _ => {
                        let version = |known: &str| {
                            known
                                .strip_prefix(name)
                                .and_then(|rest| rest.strip_prefix("_v"))
                                .is_some_and(|rest| {
                                    !rest.is_empty()
                                        && rest.bytes().all(|byte| byte.is_ascii_digit())
                                })
                        };
                        let all = self.by_name.iter().filter(|(known, _)| version(known));
                        let all = all.flat_map(|(_, ids)| ids.iter().copied());
                        let all = all.filter(|id| sql(id) && generated(id));
                        match self.dbt_chosen(own, group, all) {
                            Outcome::Targets(targets, _) => guessed(targets),
                            outcome => outcome,
                        }
                    }
                }
            }
            "source" => {
                let tables = self.tables.get(&name.to_ascii_lowercase());
                let tables = tables.into_iter().flatten().copied().filter(|&id| {
                    self.symbols[id as usize].signature.starts_with("source ")
                        && Some(self.sql_schema(id)) == group
                });
                self.dbt_chosen(own, None, tables)
            }
            // A string that a macro is given and that names one table of the source in front of
            // it, or else one model.
            "argument" => {
                let source = group.map(|group| format!("source:{group}"));
                let forms = source.as_deref().into_iter().chain(["ref"]);
                forms
                    .filter_map(|form| match self.dbt_name(file, form, name) {
                        Outcome::Targets(targets, Confidence::Exact) => Some(guessed(targets)),
                        _ => None,
                    })
                    .next()
                    .unwrap_or(Outcome::External)
            }
            "macro" => {
                let mut macros = kinds(SymKind::Macro);
                // `{% test unique_rows(..) %}` is the macro `test_unique_rows`.
                if macros.is_empty()
                    && let Some(test) = name.strip_prefix("test_")
                {
                    let named = self.by_name.get(test).into_iter().flatten().copied();
                    macros = named
                        .filter(|id| {
                            let signature = &self.symbols[*id as usize].signature;
                            sql(id)
                                && (signature.starts_with("test ")
                                    || signature.starts_with("data_test "))
                        })
                        .collect();
                }
                self.dbt_chosen(own, group, macros.into_iter())
            }
            // `adapter.dispatch('cents')` runs `default__cents` or the one of the database.
            "dispatch" => {
                let ending = format!("__{name}");
                let all = self.by_name.iter().filter(|(known, _)| {
                    known
                        .strip_suffix(ending.as_str())
                        .is_some_and(|database| !database.is_empty())
                });
                let all = all
                    .flat_map(|(_, ids)| ids.iter().copied())
                    .filter(|id| sql(id) && self.symbols[*id as usize].kind == SymKind::Macro);
                match self.dbt_chosen(own, None, all) {
                    Outcome::Targets(targets, _) => guessed(targets),
                    outcome => outcome,
                }
            }
            _ => Outcome::Unresolved,
        }
    }

    /// Data files whose rows `ref` reads like a model, as nodes.
    fn dbt_seeds(&self, name: &str) -> Vec<u32> {
        let ending = format!("/{name}.csv");
        let files = self.input.files.iter().enumerate();
        files
            .filter(|(_, record)| record.path.ends_with(&ending))
            .map(|(index, _)| self.symbols.len() as u32 + index as u32)
            .collect()
    }

    /// Those of the project of the file, else those of a package that stands below it, else those
    /// of another project that is named.
    fn dbt_chosen(
        &self,
        own: usize,
        group: Option<&str>,
        nodes: impl Iterator<Item = u32>,
    ) -> Outcome {
        let projects = self.dbt_projects();
        let placed: Vec<(u32, usize)> = nodes
            .filter_map(|node| {
                let file = match self.symbols.get(node as usize) {
                    Some(symbol) => symbol.file,
                    None => node - self.symbols.len() as u32,
                };
                Some((node, self.dbt_project(file)?))
            })
            .collect();
        let (folder, _) = projects[own];
        let below = |project: usize| {
            let (other, _) = projects[project];
            folder.is_empty()
                || other
                    .strip_prefix(folder)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        let named = |project: usize| group.is_some() && projects[project].1 == group;
        let of = |keep: &dyn Fn(usize) -> bool| -> Ids {
            let kept = placed.iter().filter(|&&(_, project)| keep(project));
            let mut kept: Ids = kept.map(|&(node, _)| node).collect();
            kept.sort_unstable();
            kept.dedup();
            kept
        };
        let mut found = of(&|project| {
            if group.is_some() {
                named(project)
            } else {
                project == own
            }
        });
        if found.is_empty() && group.is_none() {
            found = of(&below);
        }
        match found.as_slice() {
            [] => Outcome::External,
            &[only] => exact(only),
            _ => Outcome::Targets(
                found
                    .into_iter()
                    .map(|node| (node, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
        }
    }
}

fn guessed(targets: Targets) -> Outcome {
    let targets = targets
        .into_iter()
        .map(|(target, _)| (target, Confidence::Inferred));
    Outcome::Targets(targets.collect(), Confidence::Inferred)
}
