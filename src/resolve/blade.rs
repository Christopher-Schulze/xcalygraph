//! Names that Laravel looks up for Blade templates (`src/extract/blade.rs`): views by their dotted
//! name, sections and stacks up the chain of `@extends`, components as class or view, Livewire
//! classes, custom directives and routes. The types of the variables of a view come from
//! everything that renders, includes or fills it.

use super::*;
use crate::extract::sfc::pascal_case;

/// Views, layouts and components that a chain is followed through.
const STEPS: usize = 16;

/// Views looked at for the place that a section fills.
const MOST_VIEWS: usize = 256;

/// Variables that Laravel gives to every view.
const GIVEN: [&str; 9] = [
    "$errors",
    "$loop",
    "$slot",
    "$attributes",
    "$component",
    "$message",
    "$__env",
    "$app",
    "$this",
];

#[derive(Default)]
pub(super) struct Blade<'a> {
    /// The layouts that a view names.
    extends: HashMap<u32, Vec<&'a str>>,
    /// Folders of applications: the outermost ones that hold `resources/views/`.
    applications: Vec<&'a str>,
    /// Class of `component:alert` or `livewire:feed` that code registers, with its file.
    aliases: HashMap<&'a str, Vec<(u32, &'a str)>>,
    /// Name prefix of the routes of a file that a route group loads.
    loads: Vec<(u32, &'a str)>,
    /// Types of the variables of a view.
    types: HashMap<(u32, &'a str), Ids>,
    /// The view that a component class shows.
    shown: HashMap<u32, u32>,
    /// Views inside a view: includes and components, and the other way round.
    parts: HashMap<u32, Ids>,
    wholes: HashMap<u32, Ids>,
}

impl<'a> Blade<'a> {
    /// The folder of the application around a path.
    fn application(&self, path: &str) -> Option<&'a str> {
        let around = |folder: &&&str| path.starts_with(**folder);
        self.applications.iter().find(around).copied()
    }
}

impl<'a> Index<'a> {
    fn blade(&self) -> &Blade<'a> {
        self.blade.get_or_init(|| self.read_blade())
    }

    pub(super) fn is_blade(&self, file: u32) -> bool {
        self.input.files[file as usize].file_type == Some(FileType::Blade)
    }

    fn blade_lines(&self, file: u32) -> impl Iterator<Item = [&'a str; 3]> {
        let lines = self
            .surface(file)
            .and_then(|surface| surface.source_identity(SourceIdentityKind::BladeData, 0));
        lines.unwrap_or("").lines().map(|line| {
            let mut parts = line.splitn(3, '\t');
            std::array::from_fn(|_| parts.next().unwrap_or(""))
        })
    }

    fn read_blade(&self) -> Blade<'a> {
        let mut blade = Blade::default();
        let files = 0..self.input.files.len() as u32;
        let mut folders: Vec<&str> = files
            .clone()
            .filter(|&file| self.is_blade(file))
            .filter_map(|file| {
                let path = self.input.files[file as usize].path.as_str();
                let at = path.find("resources/views/")?;
                (at == 0 || path[..at].ends_with('/')).then_some(&path[..at])
            })
            .collect();
        folders.sort_unstable();
        for folder in folders {
            if !blade.applications.iter().any(|it| folder.starts_with(it)) {
                blade.applications.push(folder);
            }
        }
        for file in files.clone() {
            for [form, name, value] in self.blade_lines(file) {
                match form {
                    "extends" => blade.extends.entry(file).or_default().push(name),
                    "alias" => {
                        blade.aliases.entry(name).or_default().push((file, value));
                    }
                    "load" => {
                        let path = self.input.files[file as usize].path.as_str();
                        let folder = match value.strip_prefix('.') {
                            Some(_) => path.rfind('/').map_or("", |end| &path[..=end]),
                            None => blade.application(path).unwrap_or(""),
                        };
                        let place = value.trim_start_matches(['.', '/']);
                        let place = normalize_path(&format!("{folder}{place}"));
                        if let Some(&loaded) = self.path_index.get(place.as_str()) {
                            blade.loads.push((loaded, name));
                        }
                    }
                    _ => {}
                }
            }
        }
        // Variables that one view hands to another: from, variable, to, variable.
        let mut passed: Vec<(u32, &str, u32, &str)> = Vec::new();
        for file in files.clone() {
            for [form, key, value] in self.blade_lines(file) {
                if let Some(view) = form.strip_prefix("view:")
                    && key == "*"
                    && value != "*"
                    && let Some(view) = self.blade_view(file, view)
                    && let Some((classes, _)) = self.resolve_type(file, None, None, value)
                {
                    for class in classes {
                        blade.shown.insert(class, view);
                        self.blade_properties(class, view, &mut blade.types);
                    }
                }
            }
        }
        for file in files {
            for [form, key, value] in self.blade_lines(file) {
                let Some((kind, name)) = form.split_once(':') else {
                    continue;
                };
                let view = match kind {
                    "view" => self.blade_view(file, name),
                    _ => self
                        .blade_component(&blade, file, kind, name)
                        .and_then(
                            |target| match target.checked_sub(self.symbols.len() as u32) {
                                Some(view) => Some(view),
                                None => blade.shown.get(&target).copied(),
                            },
                        ),
                };
                let Some(view) = view else { continue };
                if self.is_blade(file) && view != file {
                    let parts = blade.parts.entry(file).or_default();
                    if !parts.contains(&view) {
                        parts.push(view);
                        blade.wholes.entry(view).or_default().push(file);
                    }
                }
                if key.is_empty() {
                    continue;
                }
                if value == "*" || value.starts_with('$') {
                    passed.push((file, value.trim_start_matches('$'), view, key));
                } else if key != "*"
                    && let Some((classes, _)) = self.resolve_type(file, None, None, value)
                {
                    let known = blade.types.entry((view, key)).or_default();
                    for class in classes {
                        if !known.contains(&class) {
                            known.push(class);
                        }
                    }
                }
            }
        }
        for _ in 0..STEPS {
            let mut added: Vec<((u32, &str), u32)> = Vec::new();
            for &(from, variable, to, key) in &passed {
                let all = variable == "*";
                for (&(_, name), classes) in blade
                    .types
                    .iter()
                    .filter(|((file, name), _)| *file == from && (all || *name == variable))
                {
                    let place = (to, if all { name } else { key });
                    let known = blade.types.get(&place);
                    let new = classes
                        .iter()
                        .filter(|class| known.is_none_or(|known| !known.contains(class)));
                    added.extend(new.map(|&class| (place, class)));
                }
            }
            if added.is_empty() {
                break;
            }
            for (place, class) in added {
                let known = blade.types.entry(place).or_default();
                if !known.contains(&class) {
                    known.push(class);
                }
            }
        }
        for classes in blade.types.values_mut() {
            classes.sort_unstable();
        }
        blade
    }

    /// The typed properties of a component class are the variables of its view.
    fn blade_properties(&self, class: u32, view: u32, types: &mut HashMap<(u32, &'a str), Ids>) {
        let file = self.symbols[class as usize].file;
        let local = class - self.base[file as usize];
        let Some(surface) = self.surface(file) else {
            return;
        };
        for group in surface.fields.iter().filter(|group| group.owner == local) {
            for (name, written) in group.names.iter().zip(&group.types) {
                if let Some(name) = name.text()
                    && !written.is_empty()
                    && let Some((classes, _)) = self.resolve_type(file, None, None, written)
                {
                    types.insert((view, name.trim_start_matches('$')), classes);
                }
            }
        }
    }

    /// Whether a declaration belongs to the application around a file.
    fn same_application(&self, blade: &Blade<'a>, file: u32, symbol: u32) -> bool {
        let other = self.symbols[symbol as usize].file;
        let path = |file: u32| self.input.files[file as usize].path.as_str();
        blade.application(path(file)) == blade.application(path(other))
    }

    /// The file of a view: below `resources/views` of the application around the file.
    fn blade_view(&self, file: u32, name: &str) -> Option<u32> {
        let path = self.input.files[file as usize].path.as_str();
        let (space, name) = name.split_once("::").unwrap_or(("", name));
        let name = name.replace('.', "/");
        let mut places = vec![format!("resources/views/{name}.blade.php")];
        if !space.is_empty() {
            // The views of a package count once they are published.
            places = vec![
                format!("resources/views/vendor/{space}/{name}.blade.php"),
                format!("resources/views/vendor/{space}/html/{name}.blade.php"),
            ];
        }
        let mut folder = path;
        loop {
            folder = folder.trim_end_matches('/');
            folder = folder.rfind('/').map_or("", |end| &folder[..=end]);
            let found = places
                .iter()
                .find_map(|place| self.path_index.get(format!("{folder}{place}").as_str()));
            if found.is_some() || folder.is_empty() {
                return found.copied();
            }
        }
    }

    /// The class `App\View\Components\Forms\Input` of `forms.input`.
    fn blade_class(
        &self,
        blade: &Blade<'a>,
        file: u32,
        spaces: &[&str],
        name: &str,
    ) -> Option<u32> {
        let parts: Vec<String> = name.split('.').map(pascal_case).collect();
        let (last, folders) = parts.split_last()?;
        for space in spaces {
            let mut space = (*space).to_owned();
            for folder in folders {
                space.push('\\');
                space.push_str(folder);
            }
            for space in [space.clone(), format!("{space}\\{last}")] {
                let module = self.modules.get(&format!("php:{space}"));
                let found = module.map(|module| self.module_symbol(module, last, None));
                let class = found.into_iter().flatten().find(|&symbol| {
                    self.symbols[symbol as usize].kind.is_type()
                        && self.same_application(blade, file, symbol)
                });
                if class.is_some() {
                    return class;
                }
            }
        }
        None
    }

    /// The class or the view (as a node) of `<x-name>` or `<livewire:name>`.
    fn blade_component(&self, blade: &Blade<'a>, file: u32, kind: &str, name: &str) -> Option<u32> {
        let aliases = blade.aliases.get(format!("{kind}:{name}").as_str());
        let own = aliases.into_iter().flatten().find(|(holder, _)| {
            let path = |file: u32| self.input.files[file as usize].path.as_str();
            blade.application(path(*holder)) == blade.application(path(file))
        });
        if let Some(&(holder, class)) = own {
            let (classes, _) = self.resolve_type(holder, None, None, class)?;
            return classes.first().copied();
        }
        let node = |view: u32| self.symbols.len() as u32 + view;
        if kind == "livewire" {
            return self
                .blade_class(blade, file, &["App\\Livewire", "App\\Http\\Livewire"], name)
                .or_else(|| self.blade_view(file, &format!("livewire.{name}")).map(node));
        }
        if let Some((space, name)) = name.split_once("::") {
            return self
                .blade_view(file, &format!("{space}::components.{name}"))
                .or_else(|| self.blade_view(file, &format!("{space}::{name}")))
                .map(node);
        }
        let last = name.rsplit('.').next().unwrap_or(name);
        self.blade_class(blade, file, &["App\\View\\Components"], name)
            .or_else(|| {
                [
                    format!("components.{name}"),
                    format!("components.{name}.index"),
                    format!("components.{name}.{last}"),
                ]
                .iter()
                .find_map(|view| self.blade_view(file, view))
                .map(node)
            })
    }

    /// The `@yield` or `@stack` that a section or a push of a view fills: the nearest one up its
    /// layouts, or in a view that a layout includes. A view without a layout fills those of the
    /// views around it.
    fn blade_slot(&self, file: u32, name: &str, stack: bool) -> Ids {
        let blade = self.blade();
        let shows = |view: u32| {
            let base = self.base[view as usize];
            let symbols = self.surface(view).map_or(&[][..], |it| &it.symbols);
            (0_u32..)
                .zip(symbols)
                .find(|(_, symbol)| {
                    let signature = symbol.signature.as_str();
                    *symbol.name == *name
                        && if stack {
                            signature.starts_with("@stack(")
                        } else {
                            signature.starts_with("@yield(") || signature.ends_with(" @show")
                        }
                })
                .map(|(local, _)| base + local)
        };
        let mut seen: Ids = smallvec::smallvec![file];
        let mut level: Ids = smallvec::smallvec![file];
        // `<x-app-layout>` around the page holds the stack.
        if !blade.extends.contains_key(&file) {
            let mut parts = blade.parts.get(&file).cloned().unwrap_or_default();
            for _ in 0..2 {
                let mut found: Ids = parts.iter().filter_map(|&part| shows(part)).collect();
                if !found.is_empty() {
                    found.sort_unstable();
                    found.dedup();
                    return found;
                }
                parts = parts
                    .iter()
                    .filter_map(|part| blade.parts.get(part))
                    .flatten()
                    .copied()
                    .take(MOST_VIEWS)
                    .collect();
            }
        }
        while !level.is_empty() && seen.len() < MOST_VIEWS {
            let mut above = Ids::new();
            for &view in &level {
                let layouts: Ids = blade
                    .extends
                    .get(&view)
                    .into_iter()
                    .flatten()
                    .filter_map(|layout| self.blade_view(view, layout))
                    .collect();
                let next = if layouts.is_empty() {
                    blade.wholes.get(&view).cloned().unwrap_or_default()
                } else {
                    layouts
                };
                for view in next {
                    if !seen.contains(&view) {
                        seen.push(view);
                        above.push(view);
                    }
                }
            }
            let mut found: Ids = above.iter().filter_map(|&view| shows(view)).collect();
            if found.is_empty() {
                let parts = above
                    .iter()
                    .filter_map(|view| blade.parts.get(view))
                    .flatten();
                found = parts.filter_map(|&part| shows(part)).collect();
            }
            if !found.is_empty() {
                found.sort_unstable();
                found.dedup();
                return found;
            }
            level = above;
        }
        Ids::new()
    }

    /// The class of the signed-in user, `Auth::user()` and `$request->user()`: `User` of the
    /// application.
    pub(super) fn laravel_user(&self, file: u32, receiver: &str) -> Option<Ids> {
        if self.file_type(file) != Some(FileType::Php) {
            return None;
        }
        let written: String = receiver
            .chars()
            .filter(|ch| !matches!(ch, ' ' | '?' | '\\' | '\n'))
            .collect();
        let user = matches!(
            written.as_str(),
            "Auth::user()" | "auth()->user()" | "request()->user()" | "$request->user()"
        );
        if !user {
            return None;
        }
        let mut found: Ids = self
            .types_by_name
            .get("User")?
            .iter()
            .copied()
            .filter(|&class| {
                let module = self.module_of(self.symbols[class as usize].file);
                self.modules.modules[module as usize]
                    .key
                    .ends_with("\\Models")
            })
            .collect();
        self.retain_nearest(file, &mut found);
        (found.len() == 1).then_some(found)
    }

    /// The types of a variable that nothing in the view itself states.
    pub(super) fn blade_variable(&self, file: u32, name: &str) -> Option<Ids> {
        let found = self
            .blade()
            .types
            .get(&(file, name.trim_start_matches('$')))?;
        (!found.is_empty()).then(|| found.clone())
    }

    /// Methods of models, collections, pages and texts of Laravel: such a name alone says
    /// nothing about a class of the project.
    pub(super) fn is_laravel_member(&self, file: u32, name: &str) -> bool {
        self.is_blade(file)
            && matches!(
                name,
                "all"
                    | "appends"
                    | "class"
                    | "count"
                    | "currentPage"
                    | "diffForHumans"
                    | "each"
                    | "except"
                    | "exists"
                    | "firstItem"
                    | "firstWhere"
                    | "forget"
                    | "fresh"
                    | "getAttribute"
                    | "getKey"
                    | "getMessage"
                    | "getOptions"
                    | "getPageName"
                    | "getUrlRange"
                    | "groupBy"
                    | "hasMorePages"
                    | "hasPages"
                    | "id"
                    | "isEmpty"
                    | "isNotEmpty"
                    | "isPast"
                    | "lastItem"
                    | "lastPage"
                    | "links"
                    | "load"
                    | "merge"
                    | "name"
                    | "nextPageUrl"
                    | "onFirstPage"
                    | "only"
                    | "path"
                    | "perPage"
                    | "pluck"
                    | "previousPageUrl"
                    | "render"
                    | "resource"
                    | "save"
                    | "sortBy"
                    | "sum"
                    | "take"
                    | "toArray"
                    | "toDateString"
                    | "toHtml"
                    | "toIso8601String"
                    | "toJson"
                    | "total"
                    | "unique"
                    | "update"
                    | "url"
                    | "user"
                    | "where"
                    | "with"
                    | "withQueryString"
            )
    }

    /// Whether Laravel gives the variable to every view.
    pub(super) fn is_blade_given(&self, file: u32, name: &str) -> bool {
        self.is_blade(file) && GIVEN.contains(&name)
    }

    /// The declarations of a route name: `photos.show` can stand for `Route::resource('photos')`,
    /// and a group that loads a file gives its routes a prefix.
    fn laravel_route<I: Iterator<Item = u32>>(
        &self,
        blade: &Blade<'a>,
        name: &str,
        named: impl Fn(&str) -> I,
    ) -> Ids {
        let prefix = |symbol: u32| {
            let file = self.symbols[symbol as usize].file;
            blade
                .loads
                .iter()
                .find(|(loaded, _)| *loaded == file)
                .map_or("", |&(_, prefix)| prefix)
        };
        // `(index,show)` of a resource; names of several words keep it in the facts alone.
        let actions = |symbol: u32| {
            let file = self.symbols[symbol as usize].file;
            let local = symbol - self.base[file as usize];
            self.surface(file)
                .and_then(|surface| surface.symbols.get(local as usize))
                .and_then(|route| route.signature.as_str().rsplit_once('('))
                .map(|(_, actions)| actions.trim_end_matches(')').to_owned())
        };
        let mut found = Ids::new();
        let mut prefixes: Vec<&str> = blade.loads.iter().map(|&(_, prefix)| prefix).collect();
        prefixes.push("");
        prefixes.sort_unstable();
        prefixes.dedup();
        for before in prefixes {
            let Some(own) = name.strip_prefix(before) else {
                continue;
            };
            found.extend(
                named(&format!("route {own}"))
                    .filter(|&symbol| actions(symbol).is_none() && prefix(symbol) == before),
            );
            let Some((resource, action)) = own.rsplit_once('.') else {
                continue;
            };
            found.extend(named(&format!("route {resource}")).filter(|&symbol| {
                prefix(symbol) == before
                    && actions(symbol).is_some_and(|it| it.split(',').any(|it| it == action))
            }));
        }
        found
    }

    /// What a name in the form `form` means.
    pub(super) fn blade_name(&self, file: u32, form: &str, name: &str) -> Outcome {
        let node = |view: u32| self.symbols.len() as u32 + view;
        let blade = self.blade();
        let named = |name: &str| {
            let known = self.by_name.get(name).into_iter().flatten().copied();
            known.filter(|&symbol| self.same_application(blade, file, symbol))
        };
        // `[OrderController::class, 'show']`, a class alone is called itself.
        if let Some(class) = form.strip_prefix("action:") {
            let name = if name.is_empty() { "__invoke" } else { name };
            let types = self.resolve_type(file, None, None, class);
            let methods: Ids = types
                .into_iter()
                .flat_map(|(types, _)| types)
                .flat_map(|class| self.members(class, name))
                .collect();
            return match methods.as_slice() {
                &[only] => exact(only),
                _ => Outcome::External,
            };
        }
        let found: Ids = match form {
            "view" => self.blade_view(file, name).map(node).into_iter().collect(),
            "section" => self.blade_slot(file, name, false),
            "stack" => self.blade_slot(file, name, true),
            "component" | "livewire" => self
                .blade_component(blade, file, form, name)
                .into_iter()
                .collect(),
            "directive" => {
                let bare = ["else", "end", "unless"]
                    .iter()
                    .find_map(|word| name.strip_prefix(word));
                [Some(name), bare]
                    .into_iter()
                    .flatten()
                    .map(|name| {
                        // Keyframes of a stylesheet have such names, too.
                        named(&format!("@{name}"))
                            .filter(|&symbol| self.symbols[symbol as usize].kind == SymKind::Fn)
                            .collect::<Ids>()
                    })
                    .find(|found| !found.is_empty())
                    .unwrap_or_default()
            }
            "route" => self.laravel_route(blade, name, named),
            _ => Ids::new(),
        };
        match found.as_slice() {
            [] => Outcome::External,
            &[only] => exact(only),
            several if several.len() <= MAX_DISPATCH => Outcome::Targets(
                several
                    .iter()
                    .map(|&target| (target, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
            _ => Outcome::Ambiguous,
        }
    }
}
