//! Terraform addresses: blocks of the module directory, the variables that the arguments of a local
//! module set and the outputs that its results read.

use super::*;

/// Files of one directory that see each other: Terraform with its variables and tests, Packer, and
/// other HCL (Terragrunt, Nomad), where every file stands alone.
#[derive(PartialEq)]
enum Family {
    Terraform,
    Packer,
    Alone,
}

fn family(path: &str) -> Family {
    if path.ends_with(".pkr.hcl") {
        Family::Packer
    } else if path.ends_with(".tf") || path.ends_with(".tfvars") || path.ends_with(".tftest.hcl") {
        Family::Terraform
    } else {
        Family::Alone
    }
}

/// `override.tf` and `main_override.tf` change blocks that other files declare.
fn overrides(path: &str) -> bool {
    path.ends_with("_override.tf") || path.rsplit('/').next() == Some("override.tf")
}

impl Index<'_> {
    pub(super) fn terraform_value(&self, file: u32, reference: &Ref) -> Outcome {
        let directory = match reference.qualifier.as_deref() {
            None => Some(self.module_of(file)),
            Some(qualifier) => match qualifier.strip_prefix(facts::MODULE_ARGUMENT) {
                Some(source) => self.terraform_module(file, source),
                None => qualifier
                    .strip_prefix(facts::MODULE_RESULT)
                    .and_then(|module| self.terraform_source(file, module)),
            },
        };
        let Some(directory) = directory else {
            return Outcome::External;
        };
        let mut found = self.terraform_blocks(directory, file, &reference.name);
        // A test in `tests/` checks the module above it.
        let path = &self.input.files[file as usize].path;
        if found.is_empty()
            && reference.qualifier.is_none()
            && path.ends_with(".tftest.hcl")
            && modules::parent_dir(path).rsplit('/').next() == Some("tests")
            && let Some(above) = self.terraform_module(file, "..")
        {
            found = self.terraform_blocks(above, file, &reference.name);
        }
        pick(&found, Confidence::Exact)
    }

    /// The blocks of an address in a directory that a file means.
    fn terraform_blocks(&self, directory: u32, file: u32, name: &str) -> Ids {
        let found = self.module_symbol(directory, name, None);
        let path = |id: u32| {
            let file = self.symbols[id as usize].file;
            &self.input.files[file as usize].path
        };
        let own: Ids = found
            .iter()
            .copied()
            .filter(|&id| self.symbols[id as usize].file == file)
            .collect();
        let family_here = family(&self.input.files[file as usize].path);
        if !own.is_empty() || family_here == Family::Alone {
            return own;
        }
        let mut found: Ids = found
            .into_iter()
            .filter(|&id| family(path(id)) == family_here)
            .collect();
        if found.iter().any(|&id| !overrides(path(id))) {
            found.retain(|id| !overrides(path(*id)));
        }
        found
    }

    /// A path relative to the directory of a file; nothing above the root.
    pub(super) fn terraform_path(&self, file: u32, path: &str) -> Option<String> {
        let folder = modules::parent_dir(&self.input.files[file as usize].path);
        let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
        // `//` separates a directory inside a package.
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => drop(parts.pop()?),
                part => parts.push(part),
            }
        }
        Some(parts.join("/"))
    }

    /// The directory of a local module source.
    fn terraform_module(&self, file: u32, source: &str) -> Option<u32> {
        let path = self.terraform_path(file, source)?;
        self.modules.get(&format!("dir:{path}"))
    }

    /// The directory that `module "name"` of this directory calls.
    fn terraform_source(&self, file: u32, module: &str) -> Option<u32> {
        let calls = self.terraform_calls.get_or_init(|| {
            let mut calls = HashMap::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) != Some(FileType::Terraform) {
                    continue;
                }
                for import in self
                    .facts(file)
                    .into_iter()
                    .flat_map(|facts| &facts.imports)
                {
                    if let Some(name) = import.alias.as_deref()
                        && let Some(called) = self.terraform_module(file, &import.spec)
                    {
                        calls.insert((file, name), called);
                    }
                }
            }
            calls
        });
        let blocks = self.terraform_blocks(self.module_of(file), file, &format!("module.{module}"));
        blocks.iter().find_map(|&block| {
            calls
                .get(&(self.symbols[block as usize].file, module))
                .copied()
        })
    }

    pub(super) fn terraform_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        let mut called: HashSet<u32> = HashSet::default();
        for import in &facts.imports {
            imports.line = import.line;
            let Some(module) = self
                .terraform_module(file, &import.spec)
                .filter(|&module| called.insert(module))
            else {
                continue;
            };
            imports.modules.push(module);
            for &other in self.modules.files_of(module) {
                if other != file && self.input.files[other as usize].path.ends_with(".tf") {
                    imports.file(other);
                }
            }
        }
    }
}
