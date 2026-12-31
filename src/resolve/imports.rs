//! Import and module rules of the smaller languages (Zig, Lua, R, Elixir, Erlang, Dart, Swift, Ruby, OCaml).

use super::Ids;
use super::surface::{Around, around_lines};
use super::*;

/// Zig names that lead to other names; longer chains are a cycle.
const ZIG_ALIASES: usize = 8;

/// The packages of Dart by their name and every file by its path below a `lib/`.
#[derive(Default)]
pub(super) struct DartLibraries<'a> {
    packages: HashMap<&'a str, &'a str>,
    files: HashMap<&'a str, Ids>,
}

impl<'a> Index<'a> {
    /// `require` and `require_relative`: `.rb` files relative to the file, the root and `lib/`;
    /// gems outside the root are external.
    pub(super) fn ruby_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        // `include Helpers` outside of a class: its methods are callable in the whole file.
        for reference in &facts.refs {
            if reference.kind == RefKind::Implement
                && reference.scope.is_none()
                && reference.qualifier.is_none()
                && let Some(modules) = self.ruby_constant(file, None, &reference.name)
            {
                imports.line = reference.line;
                for module in modules {
                    self.import_members(file, module, imports);
                }
            }
        }
        for import in &facts.imports {
            imports.line = import.line;
            let spec = import.spec.trim_end_matches(".rb");
            let target = [format!("{spec}.rb"), format!("lib/{spec}.rb")]
                .iter()
                .find_map(|candidate| self.file_by_path(file, candidate));
            match target {
                Some(target) if target != file => imports.file(target),
                Some(_) => {}
                None if !spec.starts_with('.') => {
                    imports
                        .externals
                        .push(spec.split('/').next().unwrap_or(spec).to_owned());
                }
                None => {}
            }
        }
    }

    /// Source directory (`R/`) of the local R package named `name` (`DESCRIPTION` `Package:`).
    pub(super) fn r_package_dir(&self, name: &str) -> Option<String> {
        self.input
            .files
            .iter()
            .enumerate()
            .find_map(|(index, record)| {
                let is_description =
                    record.path == "DESCRIPTION" || record.path.ends_with("/DESCRIPTION");
                if !is_description {
                    return None;
                }
                let manifest = self.facts(index as u32)?.manifest.as_ref()?;
                (manifest.module.as_deref() == Some(name)).then(|| {
                    let dir = modules::parent_dir(&record.path);
                    if dir.is_empty() {
                        "R".to_owned()
                    } else {
                        format!("{dir}/R")
                    }
                })
            })
    }

    /// `source("x.R")` relative to the file or the root; `library(pkg)` of a local package
    /// makes its `R/` functions visible, other packages are external.
    pub(super) fn r_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        // Tests, vignettes and scripts of a package run with its namespace loaded (testthat).
        let path = &self.input.files[file as usize].path;
        let mut dir = modules::parent_dir(path);
        // `helper-*.R` beside a test file.
        if let Some(module) = self.modules.get(&format!("dir:{dir}"))
            && module != self.module_of(file)
        {
            imports.globs.push(module);
            imports.modules.push(module);
        }
        loop {
            let description = if dir.is_empty() {
                "DESCRIPTION".to_owned()
            } else {
                format!("{dir}/DESCRIPTION")
            };
            if self.path_index.contains_key(description.as_str()) {
                let source = if dir.is_empty() {
                    "R".to_owned()
                } else {
                    format!("{dir}/R")
                };
                if let Some(module) = self.modules.get(&format!("dir:{source}"))
                    && module != self.module_of(file)
                {
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                break;
            }
            if dir.is_empty() {
                break;
            }
            dir = modules::parent_dir(dir);
        }
        for import in &facts.imports {
            imports.line = import.line;
            if import.spec.to_ascii_lowercase().ends_with(".r") {
                if let Some(target) = self
                    .file_by_path(file, &import.spec)
                    .filter(|&target| target != file)
                {
                    imports.file(target);
                    let module = self.module_of(target);
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                continue;
            }
            let local = self
                .r_package_dir(&import.spec)
                .and_then(|dir| self.modules.get(&format!("dir:{dir}")));
            match local {
                Some(module) => {
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None => imports.externals.push(import.spec.to_string()),
            }
        }
    }

    /// `open M` / `include M`: the file module `M` of the root becomes visible; library modules
    /// are external.
    pub(super) fn ocaml_imports(&self, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            let head = import.spec.split('.').next().unwrap_or(&import.spec);
            match self.modules.get(&format!("ocaml:{head}")) {
                Some(module) => {
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None if self.module_symbols(head, FileType::OCaml).is_empty() => {
                    imports.externals.push(head.to_owned());
                }
                None => {}
            }
        }
    }

    /// Elixir modules of the root named `name` (`Store.Repo`). Nested `defmodule`s carry the
    /// enclosing modules' names; inside `file` a nested module is also reachable by its own
    /// name (Elixir's implicit alias).
    pub(super) fn elixir_modules(&self, name: &str, file: u32) -> Ids {
        let mut candidates: Ids = Ids::new();
        let mut suffix = name;
        loop {
            candidates.extend(self.by_name.get(suffix).into_iter().flatten().copied());
            match suffix.split_once('.') {
                Some((_, rest)) => suffix = rest,
                None => break,
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        let modules = |symbol: &u32| {
            let symbol = &self.symbols[*symbol as usize];
            symbol.kind.is_type() && self.file_type(symbol.file) == Some(FileType::Elixir)
        };
        let exact: Ids = candidates
            .iter()
            .filter(|symbol| modules(symbol) && self.elixir_full_name(**symbol) == name)
            .copied()
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        candidates
            .into_iter()
            .filter(|symbol| {
                modules(symbol)
                    && self.symbols[*symbol as usize].file == file
                    && self.symbols[*symbol as usize].name == name
            })
            .collect()
    }

    /// `Outer.Inner` for a `defmodule Inner` nested in `defmodule Outer`.
    pub(super) fn elixir_full_name(&self, symbol: u32) -> String {
        let mut name = self.symbols[symbol as usize].name.to_string();
        let mut parent = self.symbols[symbol as usize].parent;
        while parent != NONE {
            let outer = &self.symbols[parent as usize];
            if outer.kind.is_type() {
                name = format!("{}.{name}", outer.name);
            }
            parent = outer.parent;
        }
        name
    }

    /// `alias A.B` binds `B`; `import A.B` makes the module's functions visible, `use A.B` those
    /// that its macro imports or writes.
    /// Modules outside the root are external.
    pub(super) fn elixir_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            self.elixir_import(file, import, imports);
        }
        // `use Store` runs a function or macro of `Store` that writes imports into this module.
        let mut used: Vec<&facts::Import> = facts
            .imports
            .iter()
            .filter(|import| import.reexport)
            .collect();
        let mut next = 0;
        while let Some(&import) = used.get(next) {
            next += 1;
            for module in self.elixir_modules(&import.spec, file) {
                let Some(brings) = self.facts(self.symbols[module as usize].file) else {
                    continue;
                };
                // `using do quote do import Shop.Case end end` of a template for tests.
                let template = brings.imports.iter().find(|import| {
                    import.reexport && import.spec.as_str() == "ExUnit.CaseTemplate"
                });
                for brought in &brings.imports {
                    let written = brings.symbols.iter().any(|symbol| {
                        symbol.kind().is_callable()
                            && (symbol.line..=symbol.end_line).contains(&brought.line)
                    }) || template
                        .is_some_and(|template| template.line < brought.line);
                    let known = used.iter().any(|known| known.spec == brought.spec);
                    if !written || known && brought.reexport {
                        continue;
                    }
                    self.elixir_brought(file, brought, imports);
                    if brought.reexport {
                        used.push(brought);
                    }
                }
            }
        }
    }

    /// The full name of a module that is written with an alias in front: `State.Row` behind
    /// `alias Shop.State`, whether or not `Shop.State` is a module itself.
    fn elixir_aliased(&self, file: u32, name: &str, line: u32) -> Option<String> {
        let facts = self.facts(file)?;
        let mut path = name.to_owned();
        for step in 0..4 {
            let (first, rest) = match path.split_once('.') {
                Some((first, rest)) => (first, Some(rest)),
                None => (path.as_str(), None),
            };
            let alias = facts.imports.iter().rev().find(|import| {
                let known = import.alias.as_ref().map(|alias| alias.as_str());
                import.line <= line
                    && known.is_some_and(|alias| alias.rsplit('.').next() == Some(first))
                    && import.spec.as_str() != path
                    && !import.spec.starts_with(&format!("{first}."))
            });
            let Some(alias) = alias else {
                return (step > 0).then_some(path);
            };
            path = match rest {
                Some(rest) => format!("{}.{rest}", alias.spec),
                None => alias.spec.to_string(),
            };
        }
        None
    }

    /// The module behind `__MODULE__.Row`, `@rows` with `@rows Shop.Rows`, and a path whose alias
    /// names no module.
    pub(super) fn elixir_stated(
        &self,
        file: u32,
        reference: &Ref,
        qualifier: &str,
    ) -> Option<String> {
        let mut around = self.base[file as usize] + reference.scope?;
        while !self.symbols[around as usize].kind.is_type() {
            around = self.symbols[around as usize].parent;
            if around == NONE {
                return None;
            }
        }
        if let Some(rest) = qualifier.strip_prefix("__MODULE__.") {
            return Some(format!("{}.{rest}", self.elixir_full_name(around)));
        }
        let Some(attribute) = qualifier.strip_prefix('@') else {
            let full = self.elixir_aliased(file, qualifier, reference.line)?;
            return (!self.elixir_modules(&full, file).is_empty()).then_some(full);
        };
        let (attribute, rest) = match attribute.split_once('.') {
            Some((attribute, rest)) => (attribute, Some(rest)),
            None => (attribute, None),
        };
        let facts = self.facts(file)?;
        let (_, symbol) = self
            .named_symbols(file, facts, attribute)
            .filter(|(_, symbol)| {
                symbol.line <= reference.line
                    && *symbol.name == *attribute
                    && symbol.signature.starts_with('@')
                    && symbol
                        .parent
                        .map(|parent| self.base[file as usize] + parent)
                        == Some(around)
            })
            .max_by_key(|(_, symbol)| symbol.line)?;
        let written = symbol.signature.as_str().strip_prefix('@')?;
        let written = written.strip_prefix(attribute)?.trim();
        let plain = written.starts_with(|ch: char| ch.is_ascii_uppercase())
            && written
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'));
        if !plain {
            return None;
        }
        let full = self
            .elixir_aliased(file, written, symbol.line)
            .unwrap_or_else(|| written.to_owned());
        Some(match rest {
            Some(rest) => format!("{full}.{rest}"),
            None => full,
        })
    }

    /// An import that a macro writes: names only, the file itself does not name the module.
    fn elixir_brought(&self, file: u32, import: &facts::Import, imports: &mut Imports) {
        let modules = self.elixir_modules(&import.spec, file);
        if modules.is_empty() {
            return;
        }
        if let Some(alias) = &import.alias {
            let local = alias.rsplit('.').next().unwrap_or(alias).to_owned();
            imports
                .names
                .entry(local)
                .or_insert(Target::Symbols(modules));
        } else {
            for module in modules {
                self.import_members(file, module, imports);
            }
        }
    }

    /// The functions `name` that `use Store` writes into `module`: they stand inside of a macro or
    /// function of `Store`. Which helper of `Store` runs besides `__using__` is not known.
    pub(super) fn elixir_written(&self, module: u32, name: &str) -> (Ids, Confidence) {
        // The function around a function and the module of both.
        let writer = |symbol: u32| -> Option<(u32, u32)> {
            let symbol = &self.symbols[symbol as usize];
            let around = self.symbols.get(symbol.parent as usize)?;
            (symbol.kind.is_callable() && around.kind.is_callable() && around.parent != NONE)
                .then_some((symbol.parent, around.parent))
        };
        let mut written: Ids = self
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| writer(symbol).is_some())
            .collect();
        if written.is_empty() {
            return (written, Confidence::Exact);
        }
        let mut used: Ids = smallvec::smallvec![module];
        let mut next = 0;
        while let Some(&user) = used.get(next) {
            for &(around, brought) in self.elixir_uses(self.symbols[user as usize].file) {
                // `use` of the module itself, then those that its macros write.
                let holder = if next == 0 {
                    around
                } else {
                    self.symbols[around as usize].parent
                };
                if holder == user && !used.contains(&brought) {
                    used.push(brought);
                }
            }
            next += 1;
        }
        written.retain(|symbol| {
            writer(*symbol).is_some_and(|(_, module)| used[1..].contains(&module))
        });
        let certain = written.iter().all(|&symbol| {
            writer(symbol)
                .is_some_and(|(around, _)| self.symbols[around as usize].name == "__using__")
        });
        let confidence = if certain {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        (written, confidence)
    }

    fn elixir_uses(&self, file: u32) -> &[(u32, u32)] {
        self.elixir_uses[file as usize].get_or_init(|| {
            let Some(facts) = self.facts(file) else {
                return Vec::new();
            };
            let mut uses = Vec::new();
            for import in facts.imports.iter().filter(|import| import.reexport) {
                let Some(around) = enclosing_item(facts, import.line) else {
                    continue;
                };
                let around = self.base[file as usize] + around;
                let modules = self.elixir_modules(&import.spec, file);
                uses.extend(modules.into_iter().map(|module| (around, module)));
            }
            uses
        })
    }

    fn elixir_import(&self, file: u32, import: &facts::Import, imports: &mut Imports) {
        let spec = import.spec.as_str();
        let mut modules = self.elixir_modules(spec, file);
        if modules.is_empty()
            && let Some(full) = self.elixir_aliased(file, spec, import.line)
        {
            modules = self.elixir_modules(&full, file);
        }
        if modules.is_empty() {
            imports
                .externals
                .push(spec.split('.').next().unwrap_or(spec).to_owned());
            return;
        }
        for &module in &modules {
            let target = self.symbols[module as usize].file;
            if target != file {
                imports.file(target);
            }
            imports.modules.push(self.module_of(target));
        }
        if let Some(alias) = &import.alias {
            let local = alias.rsplit('.').next().unwrap_or(alias).to_owned();
            imports.names.insert(local, Target::Symbols(modules));
        } else if !import.reexport {
            // `use Store` alone makes no function of `Store` visible.
            imports.globs.extend(
                modules
                    .iter()
                    .map(|&module| self.module_of(self.symbols[module as usize].file)),
            );
            // `import Plug.Conn`: the module's functions are callable unqualified.
            if import.names.is_empty() {
                for &module in &modules {
                    self.import_members(file, module, imports);
                }
            }
        }
    }

    fn erlang_include(&self, file: u32, spec: &str) -> Option<u32> {
        let name = spec.trim_start_matches("./");
        [
            name.to_owned(),
            format!("../include/{name}"),
            format!("include/{name}"),
        ]
        .iter()
        .find_map(|candidate| self.file_by_path(file, candidate))
        .or_else(|| self.erlang_library_file(file, name))
        .filter(|&target| target != file)
    }

    /// `store/include/row.hrl` of the application `store`, which a directory above the file is or
    /// holds.
    fn erlang_library_file(&self, file: u32, name: &str) -> Option<u32> {
        let (application, rest) = name.split_once('/')?;
        let mut dir = modules::parent_dir(&self.input.files[file as usize].path);
        loop {
            let inside = |path: String| {
                if dir.is_empty() {
                    path
                } else {
                    format!("{dir}/{path}")
                }
            };
            let is_application = [
                format!("src/{application}.app.src"),
                format!("ebin/{application}.app"),
            ]
            .into_iter()
            .any(|path| self.path_index.contains_key(inside(path).as_str()));
            let found = [
                inside(if is_application {
                    rest.to_owned()
                } else {
                    name.to_owned()
                }),
                inside(format!("apps/{name}")),
            ]
            .iter()
            .find_map(|path| self.path_index.get(path.as_str()).copied());
            if found.is_some() || dir.is_empty() {
                return found;
            }
            dir = modules::parent_dir(dir);
        }
    }

    /// `?LIMIT`: the macro of the file, else of the headers it includes, nearest first.
    pub(super) fn erlang_macro(&self, file: u32, name: &str) -> Option<u32> {
        let mut files = vec![file];
        let mut next = 0;
        while let Some(&current) = files.get(next) {
            next += 1;
            let Some(facts) = self.facts(current) else {
                continue;
            };
            let found = self
                .named_symbols(current, facts, name)
                .find(|(_, symbol)| symbol.kind() == SymKind::Const && *symbol.name == *name);
            if let Some((local, _)) = found {
                return Some(self.base[current as usize] + local as u32);
            }
            for import in &facts.imports {
                if import.spec.ends_with(".hrl")
                    && let Some(header) = self.erlang_include(current, &import.spec)
                    && !files.contains(&header)
                {
                    files.push(header);
                }
            }
        }
        None
    }

    /// `-include("x.hrl")` (relative, `include/`), `-import(m, [...])`: `m`'s functions visible.
    pub(super) fn erlang_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            let spec = import.spec.as_str();
            if spec.ends_with(".hrl") || spec.ends_with(".erl") {
                if let Some(target) = self.erlang_include(file, spec) {
                    imports.file(target);
                }
                continue;
            }
            match self.modules.get(&format!("erl:{spec}")) {
                Some(module) => {
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None => imports.externals.push(spec.to_owned()),
            }
        }
    }

    /// The file that `require "a.b"` loads: below the root or, as programs and their tests set
    /// `package.path`, below a folder around the file that asks for it.
    pub(super) fn lua_module_file(&self, file: u32, spec: &str) -> Option<u32> {
        // `~rows`: beside the file, `require(path .. ".rows")`.
        if let Some(module) = spec.strip_prefix('~') {
            let own = &self.input.files[file as usize].path;
            let folder = &own[..own.rfind('/').map_or(0, |slash| slash + 1)];
            let path = module.replace('.', "/");
            return [".lua", "/init.lua"].iter().find_map(|end| {
                let candidate = format!("{folder}{path}{end}");
                self.path_index.get(candidate.as_str()).copied()
            });
        }
        let path = spec.replace('.', "/");
        let below = |folder: &str| {
            ["", "lua/", "src/", "lib/"].iter().find_map(|base| {
                [
                    format!("{folder}{base}{path}.lua"),
                    format!("{folder}{base}{path}/init.lua"),
                ]
                .iter()
                .find_map(|candidate| self.path_index.get(candidate.as_str()).copied())
            })
        };
        let own = &self.input.files[file as usize].path;
        below("").or_else(|| {
            own.rmatch_indices('/')
                .find_map(|(slash, _)| below(&own[..=slash]))
        })
    }

    /// `local m = require("a.b")`: `a/b.lua` or `a/b/init.lua` under the root, `lua/` or `src/`;
    /// lexical aliases live on their uses. Other modules are external rocks.
    pub(super) fn lua_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            // `.toc` file lists name files relative to the manifest.
            if import.spec.ends_with(".lua") || import.spec.ends_with(".xml") {
                if let Some(target) = self.file_by_path(file, &import.spec) {
                    imports.file(target);
                }
                continue;
            }
            let Some(target) = self
                .lua_module_file(file, &import.spec)
                .filter(|&target| target != file)
            else {
                let head = import
                    .spec
                    .split('.')
                    .next()
                    .unwrap_or(&import.spec)
                    .to_owned();
                if !head.starts_with('~') {
                    imports.externals.push(head);
                }
                continue;
            };
            imports.file(target);
            imports.modules.push(self.module_of(target));
        }
    }

    /// Root file of a named module `b.addModule("name", ...)` in a `build.zig` of the root; the
    /// first definition in path order wins.
    pub(super) fn zig_named_module(&self, name: &str) -> Option<u32> {
        self.input
            .files
            .iter()
            .enumerate()
            .find_map(|(index, record)| {
                if !(record.path == "build.zig" || record.path.ends_with("/build.zig")) {
                    return None;
                }
                let import = self
                    .facts(index as u32)?
                    .imports
                    .iter()
                    .find(|import| import.reexport && import.alias.as_deref() == Some(name))?;
                self.file_by_path(index as u32, &import.spec)
            })
    }

    /// `const x = @import("x.zig")`: a file relative to the importer binds `x`; named modules of
    /// `build.zig` resolve to their root file; `std`, `builtin` and packages are external.
    /// What `httpz.Request.State` names: every step is a file, a name that the file declares or
    /// takes over (`pub const Request = request.Request;`), or a type inside of a type.
    pub(super) fn zig_path(&self, file: u32, scope: Option<u32>, path: &str) -> Option<Target> {
        self.zig_steps(file, scope, path, 0)
    }

    fn zig_steps(&self, file: u32, scope: Option<u32>, path: &str, depth: usize) -> Option<Target> {
        let mut steps = path.split('.');
        let first = steps.next()?;
        let imports = self.file_imports.get(file as usize)?;
        let mut at = match imports.names.get(first) {
            // `Self` of the file, written in one of its types.
            None if first == facts::ZIG_OWN_FILE => Target::Module(self.module_of(file)),
            Some(target) => target.clone(),
            None if imports
                .zig_aliases
                .get(first)
                .is_some_and(|all| all.iter().any(|alias| alias.class == NONE)) =>
            {
                self.zig_alias(file, NONE, first, depth)?
            }
            None => Target::Symbols(self.resolve_type(file, None, scope, first)?.0),
        };
        for step in steps {
            at = match at {
                Target::Module(module) => self.zig_module_member(module, step, depth)?,
                Target::Symbols(types) => {
                    let found: Ids = self
                        .by_name
                        .get(step)
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|&symbol| {
                            let symbol = &self.symbols[symbol as usize];
                            symbol.kind.is_type() && types.contains(&symbol.parent)
                        })
                        .collect();
                    if found.is_empty() {
                        types.iter().find_map(|&class| {
                            let home = self.symbols.get(class as usize)?.file;
                            self.zig_alias(home, class, step, depth)
                        })?
                    } else {
                        Target::Symbols(found)
                    }
                }
                Target::External(_) => return None,
            };
        }
        Some(at)
    }

    /// What the name of a path in a file or in one of its types leads to.
    fn zig_alias(&self, file: u32, class: u32, name: &str, depth: usize) -> Option<Target> {
        if depth > ZIG_ALIASES {
            return None;
        }
        let alias = self
            .file_imports
            .get(file as usize)?
            .zig_aliases
            .get(name)?
            .iter()
            .find(|alias| alias.class == class)?;
        match alias.module {
            Some(module) => self.zig_module_member(module, &alias.path, depth + 1),
            None => {
                let scope = (class != NONE).then(|| class - self.base[file as usize]);
                self.zig_steps(file, scope, &alias.path, depth + 1)
            }
        }
    }

    /// Whether the file or a type around `scope` declares the type `name` itself.
    fn zig_declares(&self, file: u32, scope: Option<u32>, name: &str) -> bool {
        self.facts(file).is_some_and(|facts| {
            let around: smallvec::SmallVec<[u32; 8]> = scope_chain(facts, scope).collect();
            self.named_symbols(file, facts, name).any(|(_, symbol)| {
                *symbol.name == *name
                    && symbol.kind().is_type()
                    && symbol.parent.is_none_or(|parent| around.contains(&parent))
            })
        })
    }

    /// The type of a path; a file with fields is a type itself.
    pub(super) fn zig_type(&self, file: u32, scope: Option<u32>, path: &str) -> Option<Ids> {
        if !path.contains('.') {
            let target = match self.file_imports.get(file as usize)?.names.get(path) {
                Some(target) => target.clone(),
                None => self.zig_alias(file, NONE, path, 0)?,
            };
            return match target {
                Target::Module(module) => self.zig_file_type(module),
                // A `Config` inside of another type does not hide the one of the file.
                Target::Symbols(found) => {
                    let local = self
                        .file_imports
                        .get(file as usize)
                        .is_some_and(|imports| imports.zig_locals.contains(path));
                    (!local && !self.zig_declares(file, scope, path)).then_some(found)
                }
                Target::External(_) => None,
            };
        }
        match self.zig_path(file, scope, path)? {
            Target::Module(module) => self.zig_file_type(module),
            Target::Symbols(found) => Some(found),
            Target::External(_) => None,
        }
    }

    /// `const Server = @This();` of a file with fields.
    fn zig_file_type(&self, module: u32) -> Option<Ids> {
        self.by_module.get(&(module, facts::ZIG_FILE_TYPE)).cloned()
    }

    fn zig_module_member(&self, module: u32, name: &str, depth: usize) -> Option<Target> {
        let found = self.module_symbol(module, name, None);
        if !found.is_empty() {
            return Some(Target::Symbols(found));
        }
        let members: Ids = self
            .zig_file_type(module)
            .into_iter()
            .flatten()
            .flat_map(|class| self.members(class, name))
            .collect();
        if !members.is_empty() {
            return Some(Target::Symbols(members));
        }
        let &file = self.modules.files_of(module).first()?;
        self.file_imports
            .get(file as usize)?
            .names
            .get(name)
            .cloned()
            .or_else(|| self.zig_alias(file, NONE, name, depth))
    }

    /// The functions `name` of what a path names.
    pub(super) fn zig_member(
        &self,
        file: u32,
        scope: Option<u32>,
        path: &str,
        name: &str,
    ) -> Option<Ids> {
        let found = match self.zig_path(file, scope, path)? {
            Target::Module(module) => match self.zig_module_member(module, name, 0)? {
                Target::Symbols(found) => found,
                _ => return None,
            },
            Target::Symbols(types) => types
                .iter()
                .flat_map(|&class| self.members(class, name))
                .collect(),
            Target::External(_) => return None,
        };
        (!found.is_empty()).then_some(found)
    }

    pub(super) fn zig_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        let lines: Vec<u32> = facts.imports.iter().map(|import| import.line).collect();
        let symbols = facts.symbols.iter();
        let around = around_lines(symbols.map(|symbol| (symbol.line, symbol.end_line)), &lines);
        // Whole modules first, then declarations re-binding one of their members.
        let (members, modules): (Vec<_>, Vec<_>) = facts
            .imports
            .iter()
            .zip(around)
            .filter(|(import, _)| !import.reexport)
            .partition(|(import, _)| !import.names.is_empty());
        let base = self.base[file as usize];
        for (import, around) in modules.into_iter().chain(members) {
            imports.line = import.line;
            let own = import.spec == facts::ZIG_OWN_FILE;
            let class = match around {
                Around::Outside => Some(NONE),
                Around::Inside(at) if facts.symbols[at as usize].kind().is_type() => {
                    Some(base + at)
                }
                // A name inside of a function ends with it; on the last line of a type it may
                // stand behind it.
                Around::Inside(_) | Around::Edge => None,
            };
            if class.is_none()
                && let Some(alias) = &import.alias
            {
                imports.zig_locals.insert(alias.to_string());
            }
            if let Some(class) = class
                && let (Some(alias), Some(member)) = (&import.alias, import.names.first())
            {
                let module = if own {
                    Some(self.module_of(file))
                } else if import.spec.ends_with(".zig") {
                    self.file_by_path(file, &import.spec)
                        .map(|target| self.module_of(target))
                } else {
                    None
                };
                let path = if module.is_some() {
                    member.to_string()
                } else {
                    format!("{}.{member}", import.spec)
                };
                imports
                    .zig_aliases
                    .entry(alias.to_string())
                    .or_default()
                    .push(ZigAlias {
                        class,
                        module,
                        path,
                    });
            }
            if own {
                continue;
            }
            let target = if let Some(bound) = imports
                .names
                .get(import.spec.as_str())
                .filter(|_| !import.names.is_empty())
            {
                bound.clone()
            } else {
                let file_target = if import.spec.ends_with(".zig") {
                    self.file_by_path(file, &import.spec)
                } else if matches!(import.spec.as_str(), "std" | "builtin" | "root") {
                    None
                } else {
                    self.zig_named_module(&import.spec)
                }
                .filter(|&target| target != file);
                match file_target {
                    Some(target) => {
                        imports.file(target);
                        let module = self.module_of(target);
                        imports.modules.push(module);
                        Target::Module(module)
                    }
                    // `const x = local.y;` of a non-import: not an import.
                    None if !import.names.is_empty()
                        && !import.spec.ends_with(".zig")
                        && !matches!(import.spec.as_str(), "std" | "builtin" | "root") =>
                    {
                        continue;
                    }
                    None => {
                        if !matches!(import.spec.as_str(), "std" | "builtin" | "root") {
                            imports.externals.push(import.spec.to_string());
                        }
                        Target::External(import.spec.to_string())
                    }
                }
            };
            let target = match (&target, import.names.first()) {
                (Target::Module(module), Some(member)) => {
                    let mut found = self.module_symbol(*module, member, None);
                    if found.is_empty() {
                        found = self
                            .zig_file_type(*module)
                            .into_iter()
                            .flatten()
                            .flat_map(|class| self.members(class, member))
                            .collect();
                    }
                    if found.is_empty() {
                        continue;
                    }
                    Target::Symbols(found)
                }
                (Target::Symbols(types), Some(member)) => {
                    let found: Ids = types
                        .iter()
                        .flat_map(|&t| self.members(t, member))
                        .collect();
                    if found.is_empty() {
                        continue;
                    }
                    Target::Symbols(found)
                }
                _ => target,
            };
            if let Some(alias) = &import.alias {
                imports.names.insert(alias.to_string(), target);
            }
        }
    }

    /// `import 'package:app/src/x.dart'` (the package's `lib/`), relative imports; imported files'
    /// names become visible, with the files they `export` and their `part`s. A `part of` file
    /// sees its library and the library's imports. `dart:` libraries are the platform, other
    /// packages external.
    pub(super) fn dart_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        let mut visited: HashSet<u32> = std::iter::once(file).collect();
        for import in &facts.imports {
            imports.line = import.line;
            let Some(target) = self.dart_target(file, &import.spec, imports) else {
                continue;
            };
            imports.file(target);
            // `import 'log.dart' as log`: the names stand behind the alias only.
            if import.alias.is_some() {
                imports.modules.push(self.module_of(target));
                continue;
            }
            let (hidden, shown): (Vec<&Name>, Vec<&Name>) =
                import.names.iter().partition(|name| name.starts_with('-'));
            if !shown.is_empty() {
                for name in shown {
                    let found = self.dart_exported(target, name);
                    if !found.is_empty() {
                        imports
                            .names
                            .insert(name.to_string(), Target::Symbols(found));
                    }
                }
                imports.modules.push(self.module_of(target));
                continue;
            }
            for name in hidden {
                imports
                    .names
                    .entry(name.trim_start_matches('-').to_owned())
                    .or_insert(Target::External(String::new()));
            }
            self.dart_visible(target, imports, &mut visited);
            // `part of`: the library's own imports apply to the part.
            let library = self.facts(target);
            let is_part_of = library.is_some_and(|library| {
                library.imports.iter().any(|own| {
                    own.reexport
                        && self.dart_target(target, &own.spec, &mut Imports::default())
                            == Some(file)
                })
            });
            if is_part_of && let Some(library) = library {
                for own in library.imports.iter().filter(|own| !own.reexport) {
                    if let Some(other) = self.dart_target(target, &own.spec, imports) {
                        self.dart_visible(other, imports, &mut visited);
                    }
                }
            }
        }
    }

    /// The symbols `name` of a library and of those it exports.
    fn dart_exported(&self, library: u32, name: &str) -> Ids {
        let shown = self.dart_exports(library).iter();
        let modules: Vec<u32> = shown.map(|&file| self.module_of(file)).collect();
        self.globs_with(library, &modules, self.by_name.get(name))
            .iter()
            .flat_map(|&module| self.module_symbol(module, name, None))
            .collect()
    }

    /// Whether two files are one library: `part` names the file, `part of` the library.
    fn dart_same_library(&self, one: u32, other: u32) -> bool {
        let names = |from: u32, to: u32| {
            self.facts(from).is_some_and(|facts| {
                facts.imports.iter().any(|import| {
                    self.dart_target(from, &import.spec, &mut Imports::default()) == Some(to)
                })
            })
        };
        // An import joins the files one way, a part in both.
        let joined = |one: u32, other: u32| one == other || names(one, other) && names(other, one);
        joined(one, other)
            || self.facts(one).is_some_and(|facts| {
                facts
                    .imports
                    .iter()
                    .filter_map(|import| {
                        self.dart_target(one, &import.spec, &mut Imports::default())
                    })
                    .any(|library| joined(one, library) && joined(library, other))
            })
    }

    /// `_error(x)`: a private name of another library is never meant, whatever class above
    /// declares it.
    pub(super) fn dart_private(&self, file: u32, name: &str, outcome: Outcome) -> Outcome {
        let Outcome::Targets(targets, _) = &outcome else {
            return outcome;
        };
        let visible = |symbol: u32| {
            self.symbols
                .get(symbol as usize)
                .is_none_or(|symbol| self.dart_same_library(file, symbol.file))
        };
        if !name.starts_with('_') || targets.iter().all(|&(symbol, _)| visible(symbol)) {
            return outcome;
        }
        let own = self.module_symbol(self.module_of(file), name, None);
        if own.is_empty() {
            Outcome::Unresolved
        } else {
            pick(&own, Confidence::Exact)
        }
    }

    /// The file of `package:shop/src/row.dart`: below the `pubspec.yaml` that names the package,
    /// else the only `lib/src/row.dart`.
    pub(super) fn dart_library(&self, package: &str, path: &str) -> Option<u32> {
        let libraries = self.dart_libraries.get_or_init(|| {
            let mut found = DartLibraries::default();
            for (index, record) in self.input.files.iter().enumerate() {
                let index = index as u32;
                let record_path = record.path.as_str();
                if record_path == "pubspec.yaml" || record_path.ends_with("/pubspec.yaml") {
                    let named = self
                        .facts(index)
                        .and_then(|facts| facts.manifest.as_ref())
                        .and_then(|manifest| manifest.module.as_deref());
                    if let Some(named) = named {
                        let folder = super::modules::parent_dir(record_path);
                        found.packages.entry(named).or_insert(folder);
                    }
                }
                let below = record_path
                    .match_indices("lib/")
                    .filter(|&(at, _)| at == 0 || record_path.as_bytes()[at - 1] == b'/');
                for (at, lib) in below {
                    let inside = &record_path[at + lib.len()..];
                    found.files.entry(inside).or_default().push(index);
                }
            }
            found
        });
        if let Some(folder) = libraries.packages.get(package) {
            let named = if folder.is_empty() {
                format!("lib/{path}")
            } else {
                format!("{folder}/lib/{path}")
            };
            if let Some(&found) = self.path_index.get(named.as_str()) {
                return Some(found);
            }
        }
        match libraries.files.get(path)?.as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    }

    /// `log.message(x)` behind `import 'log.dart' as log`; nothing without such an alias.
    pub(super) fn dart_alias_member(&self, file: u32, alias: &str, name: &str) -> Option<Ids> {
        let mut named = self
            .facts(file)?
            .imports
            .iter()
            .filter(|import| import.alias.as_deref() == Some(alias))
            .peekable();
        named.peek()?;
        let mut found: Ids = named
            .filter_map(|import| self.dart_target(file, &import.spec, &mut Imports::default()))
            .flat_map(|library| self.dart_exported(library, name))
            .collect();
        found.sort_unstable();
        found.dedup();
        Some(found)
    }

    /// The extensions of all Dart files by the name of the type they add to.
    pub(super) fn dart_extended(&self) -> HashMap<&'a str, Ids> {
        let mut found: HashMap<&'a str, Ids> = HashMap::default();
        for (file, surface) in self.input.surfaces.iter().enumerate() {
            let Some(surface) = surface else { continue };
            if self.file_type(file as u32) != Some(FileType::Dart) {
                continue;
            }
            for (local, symbol) in surface.symbols.iter().enumerate() {
                if symbol.kind() == SymKind::Class
                    && let Some(name) = extended(symbol.signature.as_str())
                {
                    let name = name.rsplit('.').next().unwrap_or(name);
                    let extension = self.base[file] + local as u32;
                    found.entry(name).or_default().push(extension);
                }
            }
        }
        found
    }

    /// `Store` of `extension Rows on Store`; nothing for a class.
    pub(super) fn dart_extends(&self, symbol: u32) -> Ids {
        let record = &self.symbols[symbol as usize];
        let Some(name) = extended(record.signature.as_str()) else {
            return Ids::new();
        };
        let Some(_guard) = DepthGuard::enter() else {
            return Ids::new();
        };
        self.resolve_type(record.file, None, None, name)
            .map_or_else(Ids::new, |(types, _)| types)
    }

    /// The members `name` that an extension adds to a type or to one above it. The nearest type
    /// wins; two extensions of one type are told apart by what the calling file imports, which is
    /// not known here, so they answer nothing.
    pub(super) fn dart_added(&self, type_symbol: u32, name: &str) -> Ids {
        for owner in self.declaring_types(type_symbol) {
            let class = self.symbols[owner as usize].name.as_str();
            let Some(extensions) = self.dart_extensions.get(class) else {
                continue;
            };
            let mut added = extensions
                .iter()
                .map(|&extension| (extension, self.members_direct(extension, name)))
                .filter(|(extension, members)| {
                    !members.is_empty() && self.dart_extends(*extension).contains(&owner)
                });
            if let Some((_, members)) = added.next() {
                return match added.next() {
                    Some(_) => Ids::new(),
                    None => members,
                };
            }
        }
        Ids::new()
    }

    /// A library's names and, transitively, those it re-exports become visible.
    pub(super) fn dart_visible(
        &self,
        target: u32,
        imports: &mut Imports,
        visited: &mut HashSet<u32>,
    ) {
        for &library in self.dart_exports(target) {
            if visited.insert(library) {
                let module = self.module_of(library);
                imports.globs.push(module);
                imports.modules.push(module);
            }
        }
    }

    /// The files whose names a library shows: its own and those of everything it exports.
    fn dart_exports(&self, library: u32) -> &[u32] {
        self.dart_exports[library as usize].get_or_init(|| {
            let mut seen: HashSet<u32> = std::iter::once(library).collect();
            let (mut shown, mut open) = (Vec::new(), vec![library]);
            while let Some(next) = open.pop() {
                shown.push(next);
                let Some(facts) = self.facts(next) else {
                    continue;
                };
                // The first export stands on top.
                let exports = facts.imports.iter().rev().filter(|import| import.reexport);
                for export in exports {
                    let target = self.dart_target(next, &export.spec, &mut Imports::default());
                    open.extend(target.filter(|&target| seen.insert(target)));
                }
            }
            shown.into_boxed_slice()
        })
    }

    /// `import Module`: a SwiftPM target of the root becomes visible; platform modules are
    /// dropped, other modules are external dependencies.
    pub(super) fn swift_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        let own = self.module_of(file);
        let path = self.input.files[file as usize].path.as_str();
        let beside = self.modules.swift_beside(path).iter();
        for &module in beside.filter(|&&module| module != own) {
            imports.globs.push(module);
            imports.modules.push(module);
        }
        for &module in self.modules.swift_exported(own) {
            imports.globs.push(module);
            imports.modules.push(module);
        }
        for import in &facts.imports {
            imports.line = import.line;
            match self.modules.get(&format!("swift:{}", import.spec)) {
                Some(module) => {
                    let handed = self.modules.swift_exported(module).iter();
                    for module in handed.copied().chain([module]) {
                        imports.globs.push(module);
                        imports.modules.push(module);
                    }
                    if let Some(&target) = self
                        .modules
                        .files_of(module)
                        .iter()
                        .find(|&&target| target != file)
                    {
                        imports.file(target);
                    }
                }
                None if !matches!(
                    import.spec.as_str(),
                    "Foundation"
                        | "UIKit"
                        | "AppKit"
                        | "SwiftUI"
                        | "Combine"
                        | "XCTest"
                        | "Testing"
                        | "os"
                        | "Darwin"
                        | "Dispatch"
                        | "CoreData"
                        | "CoreGraphics"
                        | "Observation"
                        | "PackageDescription"
                ) =>
                {
                    imports.externals.push(import.spec.to_string());
                }
                None => {}
            }
        }
    }
}

/// `shop.Store<T>` of `extension Rows<T> on shop.Store<T>`.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub(super) fn extended_type(signature: &str) -> Option<&str> {
    let (_, head) = signature.split_once("extension ")?;
    let (_, on) = head
        .rsplit_once(" on ")
        .or_else(|| Some(("", head.strip_prefix("on ")?)))?;
    Some(on.trim_end_matches(['{', ' ']))
}

/// `shop.Store` of `extension Rows<T> on shop.Store<T>`. An extension type has no ` on `.
fn extended(signature: &str) -> Option<&str> {
    let (_, head) = signature.split_once("extension ")?;
    let (_, on) = head.rsplit_once(" on ")?;
    let name = on.split(['<', '?']).next()?.trim();
    name.split('.').all(is_identifier).then_some(name)
}
