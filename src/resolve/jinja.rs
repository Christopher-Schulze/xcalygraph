//! Names that Jinja and Ansible look up (`src/extract/jinja.rs`, `src/extract/ansible.rs`):
//! templates in loader folders, blocks up the chain of `extends`, macros of imported templates,
//! filters, tests and globals that Python registers, and the variables of a role.

use super::*;
use crate::domain::hash::FastSet;

/// Templates that a chain is followed through.
const STEPS: usize = 16;
const MOST_TEMPLATES: usize = 256;
/// Declarations of one variable that are named.
const MOST_VALUES: usize = 32;

/// Methods of texts, lists, mappings, dates and forms: such a name says nothing about a class of
/// the project.
const OF_PYTHON: [&str; 44] = [
    "add",
    "append",
    "capitalize",
    "copy",
    "count",
    "date",
    "decode",
    "encode",
    "endswith",
    "extend",
    "find",
    "format",
    "get",
    "getlist",
    "hex",
    "index",
    "insert",
    "isoformat",
    "items",
    "join",
    "keys",
    "lower",
    "lstrip",
    "pop",
    "remove",
    "replace",
    "rsplit",
    "rstrip",
    "setdefault",
    "sort",
    "split",
    "splitlines",
    "startswith",
    "strftime",
    "strip",
    "time",
    "timestamp",
    "title",
    "total_seconds",
    "update",
    "upper",
    "values",
    "weekday",
    "zfill",
];

/// Declarations or files that a name means, and whether that is certain.
type Found = (Ids, bool);

/// What the templates and the Python of the tree state for each other.
#[derive(Default)]
pub(super) struct Jinja<'a> {
    /// Loader folders with their last slash.
    loaders: FastSet<&'a str>,
    /// The templates that one extends.
    extends: HashMap<u32, Found>,
    /// The templates that include or extend one and see it with their own names, with the names
    /// that a loop or an assignment gives a value there.
    around: HashMap<u32, Vec<(u32, &'a str)>>,
    /// Imported names: template, name there, name here.
    imports: HashMap<u32, Vec<[&'a str; 3]>>,
    /// Registered functions by `filter`, `money`, with the file that registers them.
    registered: HashMap<(&'a str, &'a str), Vec<(u32, &'a str)>>,
    /// Functions that a render call hands to a template, by name.
    handed: HashMap<(u32, &'a str), Vec<(u32, &'a str)>>,
}

/// The folder that holds a loader folder: its application.
fn application(loader: &str) -> &str {
    loader.strip_suffix("templates/").unwrap_or("")
}

/// The loader folders around a path, the outer ones first.
fn loaders(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices("templates/")
        .filter(|(at, _)| *at == 0 || path.as_bytes()[at - 1] == b'/')
        .map(|(at, _)| &path[..at + "templates/".len()])
}

impl<'a> Index<'a> {
    fn jinja(&self) -> &Jinja<'a> {
        self.jinja.get_or_init(|| self.read_jinja())
    }

    fn jinja_path(&self, file: u32) -> &'a str {
        self.input.files[file as usize].path.as_str()
    }

    fn jinja_lines(&self, file: u32) -> impl Iterator<Item = [&'a str; 4]> {
        let lines = self
            .surface(file)
            .and_then(|surface| surface.source_identity(SourceIdentityKind::JinjaNames, 0));
        lines.unwrap_or("").lines().map(|line| {
            let mut parts = line.splitn(4, '\t');
            std::array::from_fn(|_| parts.next().unwrap_or(""))
        })
    }

    fn read_jinja(&self) -> Jinja<'a> {
        let mut jinja = Jinja::default();
        let files = 0..self.input.files.len() as u32;
        for file in files.clone() {
            let path = self.jinja_path(file);
            jinja.loaders.extend(loaders(path));
        }
        for file in files {
            for [form, name, value, alias] in self.jinja_lines(file) {
                match form {
                    "extends" | "include" => {
                        let (mut targets, certain) = self.jinja_template(&jinja, file, name);
                        targets.retain(|target| *target != file);
                        for &target in &targets {
                            let around = jinja.around.entry(target).or_default();
                            if !around.iter().any(|&(known, _)| known == file) {
                                around.push((file, value));
                            }
                        }
                        if form == "extends" {
                            let known = jinja.extends.entry(file).or_insert((Ids::new(), true));
                            known.1 &= certain;
                            known.0.extend(targets);
                        }
                    }
                    "from" => jinja
                        .imports
                        .entry(file)
                        .or_default()
                        .push([name, value, alias]),
                    "filter" | "test" | "global" => jinja
                        .registered
                        .entry((form, name))
                        .or_default()
                        .push((file, value)),
                    "hand" => {
                        for target in self.jinja_template(&jinja, file, name).0 {
                            jinja
                                .handed
                                .entry((target, value))
                                .or_default()
                                .push((file, alias));
                        }
                    }
                    _ => {}
                }
            }
        }
        jinja
    }

    /// The files that a template name means: in the loader folders of the application, that of the
    /// source included, else in a theme around it, beside it or in another application, which is
    /// a guess. Which of several folders comes first is a setting.
    fn jinja_template(&self, jinja: &Jinja<'a>, file: u32, name: &str) -> Found {
        let source = self.jinja_path(file);
        let wanted = normalize_path(name);
        let base = wanted.rsplit('/').next().unwrap_or(&wanted);
        let mut found: Vec<(&str, u32)> = Vec::new();
        for &target in self.name_index.get(base).into_iter().flatten() {
            let path = self.jinja_path(target);
            if let Some(loader) = path.strip_suffix(wanted.as_str())
                && jinja.loaders.contains(loader)
            {
                found.push((loader, target));
            }
        }
        let own = |found: &(&str, u32)| source.starts_with(application(found.0));
        if found.iter().any(own) {
            found.retain(own);
            let certain = found.len() == 1;
            return (found.into_iter().map(|(_, file)| file).collect(), certain);
        }
        let one = |path: String| self.path_index.get(normalize_path(&path).as_str()).copied();
        // A theme is a loader folder of its own: `templates/bootstrap4/admin/base.html` extends
        // `admin/master.html`.
        let theme = loaders(source).filter_map(|loader| {
            let rest = &source[loader.len()..];
            one(format!(
                "{}{name}",
                &source[..loader.len() + rest.find('/')? + 1]
            ))
        });
        let beside = || one(format!("{}{name}", folder(source)));
        let template = self.file_type(file) != Some(FileType::Python);
        if let Some(found) = theme.last().or_else(|| template.then(beside).flatten()) {
            return (smallvec::smallvec![found], true);
        }
        let shared = |found: &(&str, u32)| {
            let parts = found.0.split('/').zip(source.split('/'));
            parts.take_while(|(one, other)| one == other).count()
        };
        let most = found.iter().map(shared).max();
        let near = found.into_iter().filter(|it| Some(shared(it)) == most);
        (near.map(|(_, file)| file).collect(), false)
    }

    /// Templates of a theme: `templates/simple/index.html` of `render('index.html')`.
    fn jinja_themed(&self, name: &str) -> Ids {
        let last = name.rsplit('/').next().unwrap_or(name);
        let suffix = format!("/{name}");
        self.input
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.path.ends_with(last) && file.path.ends_with(&suffix))
            .filter(|(_, file)| {
                loaders(&file.path).any(|loader| {
                    let rest = &file.path[loader.len()..];
                    rest.matches('/').count() == name.matches('/').count() + 1
                })
            })
            .map(|(at, _)| at as u32)
            .collect()
    }

    /// The blocks of a name in the nearest templates above one.
    fn jinja_blocks(&self, jinja: &Jinja<'a>, file: u32, name: &str, own: bool) -> Found {
        let mut certain = true;
        let mut level: Ids = smallvec::smallvec![file];
        let mut seen: Ids = smallvec::smallvec![file];
        for step in 0..STEPS {
            if step > 0 || own {
                let found: Ids = level
                    .iter()
                    .flat_map(|&view| self.jinja_symbols(view, name, |kind| kind == SymKind::Const))
                    .collect();
                if !found.is_empty() {
                    return (found, certain);
                }
            }
            let mut above = Ids::new();
            for (views, sure) in level.iter().filter_map(|view| jinja.extends.get(view)) {
                certain &= sure;
                for &view in views {
                    if !seen.contains(&view) {
                        seen.push(view);
                        above.push(view);
                    }
                }
            }
            level = above;
        }
        (Ids::new(), true)
    }

    fn jinja_symbols(&self, file: u32, name: &str, kind: impl Fn(SymKind) -> bool) -> Ids {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| {
                let symbol = &self.symbols[symbol as usize];
                symbol.file == file && kind(symbol.kind)
            })
            .collect()
    }

    /// A macro or an exported name of a template.
    fn jinja_exported(&self, file: u32, name: &str) -> Ids {
        let macros = self.jinja_symbols(file, name, |kind| kind == SymKind::Fn);
        if macros.is_empty() {
            self.jinja_symbols(file, name, |kind| kind == SymKind::Var)
        } else {
            macros
        }
    }

    /// The function that Python names in a file as `money` or `helpers.money`.
    fn jinja_function(&self, file: u32, path: &str) -> Ids {
        let callable = |symbol: &u32| {
            self.symbols
                .get(*symbol as usize)
                .is_some_and(|symbol| symbol.kind.is_callable() || symbol.kind.is_type())
        };
        let (qualifier, name) = path.rsplit_once('.').unwrap_or(("", path));
        if qualifier.is_empty() {
            let mut own = self.jinja_symbols(file, name, |_| true);
            own.retain(|symbol| callable(symbol) && self.symbols[*symbol as usize].parent == NONE);
            if !own.is_empty() {
                return own;
            }
        }
        let Some(imports) = self.file_imports.get(file as usize) else {
            return Ids::new();
        };
        let reference = Ref {
            kind: RefKind::Call,
            name: name.into(),
            qualifier: (!qualifier.is_empty()).then(|| qualifier.into()),
            scope: None,
            line: u32::MAX,
            arity: facts::NO_ARITY,
            byte: facts::NO_BYTE,
        };
        match self.resolve_ref(file, imports, &reference) {
            Outcome::Targets(targets, Confidence::Exact) => targets
                .into_iter()
                .map(|(target, _)| target)
                .filter(callable)
                .collect(),
            _ => Ids::new(),
        }
    }

    /// The functions that Python registers under a name, certain in the application of the
    /// template alone.
    fn jinja_registered(&self, jinja: &Jinja<'a>, file: u32, form: &str, name: &str) -> Found {
        let source = self.jinja_path(file);
        let known = jinja.registered.get(&(form, name));
        let own = |holder: u32| {
            let holder = self.jinja_path(holder);
            loaders(source).any(|loader| holder.starts_with(application(loader)))
        };
        let near = known.into_iter().flatten().any(|&(holder, _)| own(holder));
        let mut found: Ids = known
            .into_iter()
            .flatten()
            .filter(|(holder, _)| own(*holder) || !near)
            .flat_map(|&(holder, function)| self.jinja_function(holder, function))
            .collect();
        found.sort_unstable();
        found.dedup();
        (found, near)
    }

    /// What a name of the context is: a function that a render call hands over, or a macro of a
    /// template that includes or extends this one, or that this one extends. Nothing at all if one
    /// of them gives the name a value of its own.
    fn jinja_context(&self, jinja: &Jinja<'a>, file: u32, name: &str) -> Option<Ids> {
        let mut page: Ids = smallvec::smallvec![file];
        let mut found = Ids::new();
        let mut at = 0;
        while at < page.len() && page.len() < MOST_TEMPLATES {
            let view = page[at];
            at += 1;
            let mut here: Ids = jinja
                .handed
                .get(&(view, name))
                .into_iter()
                .flatten()
                .flat_map(|&(file, function)| self.jinja_function(file, function))
                .collect();
            if view != file {
                here.extend(self.jinja_exported(view, name));
                for [template, source, _] in jinja
                    .imports
                    .get(&view)
                    .into_iter()
                    .flatten()
                    .filter(|[.., alias]| *alias == name)
                {
                    for target in self.jinja_template(jinja, view, template).0 {
                        here.extend(self.jinja_exported(target, source));
                    }
                }
            }
            if here.is_empty() {
                for &(view, bound) in jinja.around.get(&view).into_iter().flatten() {
                    if bound.split(',').any(|bound| bound == name) {
                        return None;
                    }
                    if !page.contains(&view) {
                        page.push(view);
                    }
                }
                // A block also sees what the templates above it declare at their top.
                for &view in jinja
                    .extends
                    .get(&view)
                    .into_iter()
                    .flat_map(|(views, _)| views)
                {
                    if !page.contains(&view) {
                        page.push(view);
                    }
                }
            }
            found.extend(here);
        }
        found.sort_unstable();
        found.dedup();
        Some(found)
    }

    /// The folder of the role around a path, or of a playbook with `templates/` beside it.
    fn role_folder(path: &str) -> Option<&str> {
        // `roles/web/`, the innermost one.
        let named = path
            .match_indices("roles/")
            .filter(|(at, _)| *at == 0 || path.as_bytes()[at - 1] == b'/')
            .filter_map(|(at, part)| {
                let end = at + part.len();
                Some(&path[..end + path[end..].find('/')? + 1])
            })
            .last();
        named.or_else(|| {
            let mut at = 0;
            path.split_inclusive('/').find_map(|part| {
                let own = matches!(
                    part,
                    "tasks/"
                        | "handlers/"
                        | "defaults/"
                        | "vars/"
                        | "templates/"
                        | "meta/"
                        | "files/"
                );
                at += part.len();
                own.then(|| &path[..at - part.len()])
            })
        })
    }

    /// The variables of the role around a file, those of hosts and groups included; certain if
    /// they belong to the role or to the project around it.
    fn role_variables(&self, file: u32, name: &str) -> Found {
        let path = self.jinja_path(file);
        let Some(role) = Self::role_folder(path) else {
            return (Ids::new(), true);
        };
        let mut found = Ids::new();
        let mut certain = true;
        for &symbol in self.by_name.get(name).into_iter().flatten() {
            let named = &self.symbols[symbol as usize];
            if named.kind != SymKind::Var || self.file_type(named.file) != Some(FileType::Yaml) {
                continue;
            }
            let other = self.jinja_path(named.file);
            let inventory = ["host_vars/", "group_vars/"]
                .iter()
                .find_map(|part| other.find(part))
                .map(|at| &other[..at]);
            if let Some(project) = inventory {
                certain &= path.starts_with(project);
                found.push(symbol);
            } else if Self::role_folder(other) == Some(role) {
                found.push(symbol);
            }
        }
        (found, certain)
    }

    /// `site.conf.j2` of a task: `templates/` of the role, the role, then beside the task.
    fn role_template(&self, file: u32, name: &str) -> Option<u32> {
        let path = self.jinja_path(file);
        let role = Self::role_folder(path).unwrap_or_else(|| folder(path));
        let own = folder(path);
        [
            format!("{role}templates/{name}"),
            format!("{role}{name}"),
            format!("{own}templates/{name}"),
            format!("{own}{name}"),
        ]
        .iter()
        .find_map(|path| self.path_index.get(normalize_path(path).as_str()).copied())
    }

    /// What a name in the form `form` means.
    pub(super) fn jinja_name(&self, file: u32, form: &str, reference: &Ref) -> Outcome {
        let name = reference.name.as_str();
        let jinja = self.jinja();
        let node = |file: u32| self.symbols.len() as u32 + file;
        let inferred = |found: Ids| {
            if found.is_empty() || found.len() > MAX_DISPATCH {
                return Outcome::External;
            }
            Outcome::Targets(
                found
                    .into_iter()
                    .map(|target| (target, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            )
        };
        let settled = |(found, certain): Found| match found.as_slice() {
            [] => Outcome::External,
            &[only] if certain => exact(only),
            _ => inferred(found),
        };
        let files =
            |(found, certain): Found| settled((found.into_iter().map(node).collect(), certain));
        if let Some(template) = form.strip_prefix("from:") {
            let (targets, certain) = self.jinja_template(jinja, file, template);
            let found = targets
                .into_iter()
                .flat_map(|target| self.jinja_exported(target, name))
                .collect();
            return settled((found, certain));
        }
        match form {
            "view" => {
                let found = self.jinja_template(jinja, file, name);
                if found.0.is_empty() {
                    files((self.jinja_themed(name), false))
                } else {
                    files(found)
                }
            }
            "extends" | "include" | "include-alone" | "import" => {
                files(self.jinja_template(jinja, file, name))
            }
            "role" => files((self.role_template(file, name).into_iter().collect(), true)),
            "role-variable" => {
                let (variables, certain) = self.role_variables(file, name);
                let mut found: Ids = variables
                    .into_iter()
                    .filter_map(|symbol| {
                        let signature = self.symbols[symbol as usize].signature.as_str();
                        let (_, value) = signature.split_once(": ")?;
                        self.role_template(file, value.trim())
                    })
                    .collect();
                found.sort_unstable();
                found.dedup();
                files((found, certain))
            }
            "override" | "super" => settled(self.jinja_blocks(jinja, file, name, false)),
            "self" => settled(self.jinja_blocks(jinja, file, name, true)),
            "filter" | "test" => settled(self.jinja_registered(jinja, file, form, name)),
            "method" => {
                if OF_PYTHON.contains(&name) {
                    return Outcome::External;
                }
                let mut found: Ids = self
                    .by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&symbol| {
                        let symbol = &self.symbols[symbol as usize];
                        // `h.is_field_error()`: a module that the context holds.
                        let function = symbol.kind == SymKind::Fn && name.contains('_');
                        (symbol.kind == SymKind::Method || function)
                            && self.file_type(symbol.file) == Some(FileType::Python)
                    })
                    .collect();
                self.retain_nearest(file, &mut found);
                if found.len() == 1 {
                    inferred(found)
                } else {
                    Outcome::External
                }
            }
            _ => {
                // An own `set` counts behind its end alone, where the name is no free one.
                let own = self.jinja_symbols(file, name, |kind| kind == SymKind::Fn);
                if !own.is_empty() {
                    return settled((own, true));
                }
                let Some(handed) = self.jinja_context(jinja, file, name) else {
                    return Outcome::External;
                };
                if !handed.is_empty() {
                    return settled((handed, true));
                }
                let global = self.jinja_registered(jinja, file, "global", name);
                if !global.0.is_empty() {
                    return settled(global);
                }
                // One value per system: `vars/Debian.yml`, `vars/RedHat.yml`.
                let (variables, certain) = self.role_variables(file, name);
                match variables.as_slice() {
                    [] => Outcome::External,
                    &[only] if certain => exact(only),
                    _ => Outcome::Targets(
                        variables
                            .iter()
                            .take(MOST_VALUES)
                            .map(|&variable| (variable, Confidence::Inferred))
                            .collect(),
                        Confidence::Inferred,
                    ),
                }
            }
        }
    }
}
