//! Razor names that ASP.NET Core looks up by convention: views and partials in the folders of the
//! view engine, layouts, sections, pages, page handlers, actions and view components. What every
//! file below `_ViewImports.cshtml` or `_Imports.razor` sees comes from there.

use super::*;

/// Namespace of views without `@namespace`.
const VIEWS: &str = "AspNetCoreGeneratedDocument";

fn folder(path: &str) -> &str {
    path.rfind('/').map_or("", |end| &path[..=end])
}

/// The folders around a path from the inside out, the root as `""`.
fn folders(path: &str) -> impl Iterator<Item = &str> {
    let own = folder(path);
    std::iter::successors(Some(own), |at| {
        (!at.is_empty()).then(|| folder(at.trim_end_matches('/')))
    })
}

fn shared_file(path: &str) -> &'static str {
    if path.ends_with(".razor") {
        "_Imports.razor"
    } else {
        "_ViewImports.cshtml"
    }
}

/// The area that the folder of a file states.
fn area_of(path: &str) -> &str {
    path.split_once("Areas/")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map_or("", |(area, _)| area)
}

fn is_view(path: &str) -> bool {
    path.ends_with(".cshtml")
}

/// The namespace of every Razor file, as the Razor compiler derives it: from the nearest
/// `@namespace` and the folders below it, else from the root namespace of the project.
pub(super) fn namespaces(
    files: &[FileRecord],
    facts: &[Option<Box<Facts>>],
) -> HashMap<u32, String> {
    let is_razor = |record: &FileRecord| record.file_type == Some(FileType::Razor);
    if !files.iter().any(is_razor) {
        return HashMap::default();
    }
    let mut stated: HashMap<&str, &str> = HashMap::default();
    let mut projects: HashMap<&str, String> = HashMap::default();
    for (record, facts) in files.iter().zip(facts) {
        let package = facts.as_ref().and_then(|facts| facts.package.as_deref());
        if dotnet_projects::is_project(&record.path) {
            let name = record.path[folder(&record.path).len()..].rsplit_once('.');
            let name = package.or(name.map(|(name, _)| name)).unwrap_or_default();
            projects.insert(folder(&record.path), name.to_owned());
        } else if is_razor(record)
            && let Some(package) = package
        {
            stated.insert(&record.path, package);
        }
    }
    let below = |base: &str, path: &str, space: &str| {
        let mut name = space.to_owned();
        for part in folder(path)[base.len()..]
            .split('/')
            .filter(|part| !part.is_empty())
        {
            if !name.is_empty() {
                name.push('.');
            }
            name.extend(
                part.chars()
                    .map(|ch| if ch == '-' || ch == ' ' { '_' } else { ch }),
            );
        }
        name
    };
    files
        .iter()
        .enumerate()
        .filter(|(_, record)| is_razor(record))
        .map(|(file, record)| {
            let path = record.path.as_str();
            let named = stated.get(path).map(|space| (*space).to_owned());
            let shared = shared_file(path);
            let found = named.or_else(|| {
                folders(path).find_map(|at| {
                    let stated = stated.get(format!("{at}{shared}").as_str());
                    if let Some(space) = stated {
                        return Some(below(at, path, space));
                    }
                    let project = projects.get(at)?;
                    Some(if is_view(path) {
                        VIEWS.to_owned()
                    } else {
                        below(at, path, project)
                    })
                })
            });
            let space = found.unwrap_or_else(|| {
                if is_view(path) {
                    VIEWS.to_owned()
                } else {
                    below("", path, "")
                }
            });
            (file as u32, space)
        })
        .collect()
}

impl Index<'_> {
    pub(super) fn is_razor(&self, file: u32) -> bool {
        self.input.files[file as usize].file_type == Some(FileType::Razor)
    }

    /// `_ViewImports.cshtml` or `_Imports.razor` of the folders around a file, nearest first.
    pub(super) fn razor_shared(&self, file: u32) -> Ids {
        let path = self.input.files[file as usize].path.as_str();
        let shared = shared_file(path);
        folders(path)
            .filter_map(|at| {
                self.path_index
                    .get(format!("{at}{shared}").as_str())
                    .copied()
            })
            .filter(|&other| other != file)
            .collect()
    }

    /// The class that a Razor file is.
    fn razor_class(&self, file: u32) -> Option<u32> {
        let surface = self.surface(file)?;
        (self.is_razor(file) && !surface.symbols.is_empty()).then(|| self.base[file as usize])
    }

    /// Classes whose members a Razor file has beside its own.
    pub(super) fn razor_bases(&self) -> Vec<(u32, u32)> {
        (0..self.input.files.len() as u32)
            .filter_map(|file| Some((file, self.razor_class(file)?)))
            .flat_map(|(file, class)| {
                self.razor_shared(file)
                    .into_iter()
                    .filter_map(|other| self.razor_class(other))
                    .map(move |other| (class, other))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The folder of the application of a file: the one of its project, else the one that holds
    /// its `Pages`, `Views` or `Areas`.
    fn application<'p>(&self, path: &'p str) -> &'p str {
        if let Some(project) = folders(path).find(|at| self.dotnet_projects.has_project(at)) {
            return project;
        }
        ["Areas/", "Pages/", "Views/"]
            .iter()
            .filter_map(|name| {
                path.match_indices(name)
                    .map(|(at, _)| at)
                    .find(|&at| at == 0 || path.as_bytes()[at - 1] == b'/')
            })
            .min()
            .map_or(folder(path), |at| &path[..at])
    }

    fn view_at(&self, path: &str) -> Option<u32> {
        let file = *self.path_index.get(path)?;
        self.razor_class(file)
    }

    /// The view that a view names: itself by path, else the first of the folders that the engine
    /// asks. A shared view is shown for pages of any folder, so its own answer is not sure.
    fn view_from(&self, path: &str, name: &str) -> (Ids, bool) {
        let application = self.application(path);
        let own = &path[application.len()..];
        let ending = if is_view(name) { "" } else { ".cshtml" };
        let at = |place: &str| self.view_at(&format!("{application}{place}{name}{ending}"));
        if name.starts_with(['/', '~']) {
            let name = name.trim_start_matches(['~', '/']);
            let found = self.view_at(&format!("{application}{name}{ending}"));
            return (found.into_iter().collect(), true);
        }
        if is_view(name) {
            let path = normalize_path(&format!("{}{name}", folder(path)));
            return (self.view_at(&path).into_iter().collect(), true);
        }
        let area = own
            .strip_prefix("Areas/")
            .and_then(|rest| rest.split('/').next())
            .map(|area| format!("Areas/{area}/"));
        let shared = own.split('/').any(|part| part == "Shared");
        let pages = own
            .match_indices("Pages/")
            .map(|(at, _)| at)
            .find(|&at| at == 0 || own.as_bytes()[at - 1] == b'/');
        let mut places: Vec<String> = Vec::new();
        let mut order = ["Views/Shared/", "Pages/Shared/"];
        if !shared {
            match pages {
                Some(pages) => {
                    let inside = folders(own).take_while(|at| at.len() > pages);
                    places.extend(inside.map(str::to_owned));
                    order.reverse();
                }
                None => places.push(folder(own).to_owned()),
            }
        }
        if let Some(area) = &area {
            places.extend(order.iter().map(|place| format!("{area}{place}")));
        }
        places.extend(order.iter().map(|&place| place.to_owned()));
        if let Some(found) = places.iter().find_map(|place| at(place)) {
            return (std::iter::once(found).collect(), !shared);
        }
        if !shared {
            return (Ids::new(), true);
        }
        let found = self
            .name_index
            .get(format!("{name}.cshtml").as_str())
            .into_iter()
            .flatten()
            .filter(|&&file| {
                self.input.files[file as usize]
                    .path
                    .starts_with(application)
            })
            .filter_map(|&file| self.razor_class(file))
            .collect();
        (found, false)
    }

    /// The layouts that a view states itself (`src/extract/razor.rs`), separated by tabs.
    fn stated_layout(&self, file: u32) -> Option<&str> {
        self.surface(file)?
            .source_identity(SourceIdentityKind::RazorLayout, 0)
    }

    /// The nearest `_ViewStart` above a view that gives a layout.
    fn view_start(&self, path: &str) -> Option<u32> {
        let application = self.application(path);
        folders(path)
            .take_while(|at| at.len() >= application.len())
            .filter_map(|at| {
                self.path_index
                    .get(format!("{at}_ViewStart.cshtml").as_str())
                    .copied()
            })
            .find(|&start| self.stated_layout(start).is_some())
    }

    /// The layouts around a view.
    fn layouts(&self, file: u32) -> (Ids, bool) {
        let path = self.input.files[file as usize].path.as_str();
        let name = self.stated_layout(file).or_else(|| {
            self.view_start(path)
                .and_then(|start| self.stated_layout(start))
        });
        let names: Vec<&str> = name
            .into_iter()
            .flat_map(|names| names.split('\t'))
            .filter(|&name| name != "-")
            .collect();
        let mut sure = names.len() == 1;
        let mut found = Ids::new();
        for name in names {
            let (layouts, own) = self.view_from(path, name);
            sure &= own;
            found.extend(layouts);
        }
        (found, sure)
    }

    /// The views that a `_ViewStart` serves choose the layout, each from its own folder.
    fn started_layouts(&self, start: u32, name: &str) -> Ids {
        let path = self.input.files[start as usize].path.as_str();
        let mut found = Ids::new();
        for (file, record) in self.input.files.iter().enumerate() {
            let below = record.path.starts_with(folder(path)) && is_view(&record.path);
            let hidden = record.path[folder(&record.path).len()..].starts_with('_');
            if !below || hidden || self.view_start(&record.path) != Some(start) {
                continue;
            }
            for layout in self.view_from(&self.input.files[file].path, name).0 {
                if !found.contains(&layout) {
                    found.push(layout);
                }
            }
        }
        found.sort_unstable();
        found
    }

    /// The page of a name: `/Orders/Index` from the pages of its area, `Index` from the own folder.
    fn page_file(&self, path: &str, area: &str, name: &str) -> Option<u32> {
        let application = self.application(path);
        let own = &path[application.len()..];
        if !name.starts_with('/') {
            return self.view_at(&normalize_path(&format!("{}{name}.cshtml", folder(path))));
        }
        let current = own
            .strip_prefix("Areas/")
            .and_then(|rest| rest.split_once('/'))
            .filter(|(_, rest)| rest.starts_with("Pages/"))
            .map(|(area, _)| area);
        let area = match area {
            "-" => current.unwrap_or(""),
            area => area,
        };
        let home = if area.is_empty() {
            String::new()
        } else {
            format!("Areas/{area}/")
        };
        self.view_at(&format!("{application}{home}Pages{name}.cshtml"))
    }

    /// Methods of a class or the classes above it whose name one of `names` is, whatever the case.
    fn methods_named(&self, class: u32, names: &[String]) -> Ids {
        for owner in self.declaring_types(class) {
            let file = self.symbols[owner as usize].file;
            let base = self.base[file as usize];
            let Some(surface) = self.surface(file) else {
                continue;
            };
            let found: Ids = surface
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.kind() == SymKind::Method
                        && symbol.parent == Some(owner - base)
                        && names
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(&symbol.name))
                })
                .map(|(local, _)| base + local as u32)
                .collect();
            if !found.is_empty() {
                return found;
            }
        }
        Ids::new()
    }

    /// Classes of a name that the project of the file sees.
    fn classes_named(&self, file: u32, name: &str, component: bool) -> Ids {
        let mut found: Ids = self
            .types_by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&class| {
                let symbol = &self.symbols[class as usize];
                symbol.kind == SymKind::Class
                    && !self.is_razor(symbol.file)
                    && (!component || symbol.signature.contains("ViewComponent"))
            })
            .collect();
        if !self.retain_seen(file, &mut found) {
            found.clear();
        }
        found
    }

    fn view_component(&self, file: u32, name: &str) -> Ids {
        let found = self.classes_named(file, &format!("{name}ViewComponent"), true);
        if found.is_empty() {
            return self.classes_named(file, name, true);
        }
        found
    }

    /// The handler of a page: a method of its model, else of its own `@functions`.
    fn page_handler(&self, page: u32, name: &str) -> Ids {
        let file = self.symbols[page as usize].file;
        let names = [name.to_owned(), format!("{name}Async")];
        let model = self
            .field_types
            .get(&(page, "Model"))
            .and_then(|written| self.resolve_type(file, None, None, written));
        for owner in model.into_iter().flat_map(|(types, _)| types).chain([page]) {
            let found = self.methods_named(owner, &names);
            if !found.is_empty() {
                return found;
            }
        }
        Ids::new()
    }

    /// Whether an action has the name of a view in the folder of its controller.
    fn is_action_view(&self, file: u32) -> bool {
        let path = &self.input.files[file as usize].path;
        let name = &path[folder(path).len()..];
        let name = name.strip_suffix(".cshtml").unwrap_or(name);
        !self.action(file, "-:get:", name).0.is_empty()
    }

    /// The methods of an action in the form `AREA:VERB:CONTROLLER`; `-` is the area of the view.
    fn action(&self, file: u32, form: &str, name: &str) -> (Ids, bool) {
        let path = self.input.files[file as usize].path.as_str();
        let mut parts = form.splitn(3, ':');
        let [area, verb, controller] = std::array::from_fn(|_| parts.next().unwrap_or(""));
        let area = if area == "-" { area_of(path) } else { area };
        let own = path[self.application(path).len()..]
            .split_once("Views/")
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(controller, _)| controller);
        let mut sure = !controller.is_empty() || own.is_some_and(|own| own != "Shared");
        let controller = if controller.is_empty() {
            own.unwrap_or("")
        } else {
            controller
        };
        let names = [name.to_owned(), format!("{name}Async")];
        let mut found = Ids::new();
        let mut classes = self.classes_named(file, &format!("{controller}Controller"), false);
        let place = |class: &u32| {
            area_of(&self.input.files[self.symbols[*class as usize].file as usize].path)
        };
        let stated: Ids = classes
            .iter()
            .copied()
            .filter(|class| place(class) == area)
            .collect();
        if stated.is_empty() && !area.is_empty() {
            // `[Area("Admin")]` can stand on a class outside of `Areas/Admin/`.
            classes.retain(|class| place(class).is_empty());
            sure = false;
        } else {
            classes = stated;
        }
        for class in classes {
            found.extend(self.methods_named(class, &names));
        }
        if found.len() > 1 {
            let posts = |method: &u32| {
                self.symbols[*method as usize].flags & facts::FLAG_ENTRY != 0
                    && self.symbols[*method as usize]
                        .signature
                        .contains("HttpPost")
            };
            let fit: Ids = found
                .iter()
                .copied()
                .filter(|method| posts(method) == (verb == "post"))
                .collect();
            if !fit.is_empty() {
                found = fit;
            }
        }
        (found, sure)
    }

    /// The view that `View("Name")` of an action or a view component shows.
    fn result_view(&self, file: u32, scope: Option<u32>, name: &str) -> Ids {
        let path = self.input.files[file as usize].path.as_str();
        let Some(method) = scope.map(|scope| self.base[file as usize] + scope) else {
            return Ids::new();
        };
        let class = self.symbols[method as usize].parent;
        if class == NONE {
            return Ids::new();
        }
        let shows = self.symbols[class as usize]
            .signature
            .contains("ViewComponent");
        let class = self.symbols[class as usize].name.as_str();
        let application = self.application(path);
        let area = path[application.len()..]
            .strip_prefix("Areas/")
            .and_then(|rest| rest.split('/').next())
            .map(|area| format!("Areas/{area}/"));
        let mut places = Vec::new();
        let component = class.strip_suffix("ViewComponent");
        let wanted = if let Some(component) = component.or(shows.then_some(class)) {
            let name = if name.is_empty() { "Default" } else { name };
            format!("Components/{component}/{name}")
        } else if let Some(controller) = class.strip_suffix("Controller") {
            if let Some(area) = &area {
                places.push(format!("{area}Views/{controller}/"));
            }
            places.push(format!("Views/{controller}/"));
            if name.is_empty() {
                let action = self.symbols[method as usize].name.as_str();
                action.strip_suffix("Async").unwrap_or(action).to_owned()
            } else {
                name.to_owned()
            }
        } else {
            return Ids::new();
        };
        if name.starts_with(['/', '~']) {
            let name = name.trim_start_matches(['~', '/']);
            return self
                .view_at(&format!("{application}{name}"))
                .into_iter()
                .collect();
        }
        if let Some(area) = &area {
            places.push(format!("{area}Views/Shared/"));
        }
        places.extend(["Views/Shared/".to_owned(), "Pages/Shared/".to_owned()]);
        places
            .iter()
            .find_map(|place| self.view_at(&format!("{application}{place}{wanted}.cshtml")))
            .into_iter()
            .collect()
    }

    /// A file below `wwwroot` of the application or of a project that it references.
    pub(super) fn web_asset(&self, file: u32, name: &str) -> Outcome {
        let path = self.input.files[file as usize].path.as_str();
        let name = name.trim_start_matches(['~', '.', '/']);
        let node = |path: &str| {
            let found = *self.path_index.get(path)?;
            Some(exact(self.symbols.len() as u32 + found))
        };
        if let Some((library, rest)) = name
            .strip_prefix("_content/")
            .and_then(|rest| rest.split_once('/'))
        {
            return self
                .dotnet_projects
                .referenced_folders(file)
                .find(|folder| folder.trim_end_matches('/').ends_with(library))
                .and_then(|folder| node(&format!("{folder}wwwroot/{rest}")))
                .unwrap_or(Outcome::External);
        }
        let application = self.application(path);
        // The script of a component is served beside it.
        let beside = name.ends_with(".razor.js") || name.ends_with(".cshtml.js");
        node(&format!("{application}wwwroot/{name}"))
            .or_else(|| node(&format!("{application}{name}")).filter(|_| beside))
            .or_else(|| {
                self.dotnet_projects
                    .referenced_folders(file)
                    .find_map(|folder| node(&format!("{folder}wwwroot/{name}")))
            })
            .unwrap_or(Outcome::External)
    }

    /// `Html`, `User` and the other values that every view has.
    pub(super) fn is_page_value(&self, file: u32, name: &str) -> bool {
        self.is_razor(file)
            && is_view(&self.input.files[file as usize].path)
            && matches!(
                name,
                "Html"
                    | "Url"
                    | "Json"
                    | "Component"
                    | "ViewBag"
                    | "ViewContext"
                    | "ViewData"
                    | "Context"
                    | "HttpContext"
                    | "Request"
                    | "Response"
                    | "User"
                    | "ModelState"
                    | "TempData"
            )
    }

    /// Whether the project declares an extension method of the name.
    fn is_extension(&self, name: &str) -> bool {
        self.by_name.get(name).is_some_and(|symbols| {
            symbols
                .iter()
                .any(|&symbol| self.symbols[symbol as usize].signature.contains("(this "))
        })
    }

    /// `char.IsLetter(c)`, `Html.Raw(x)` of a view, `Program` of another program: names that no
    /// declaration the file sees can have.
    pub(super) fn dotnet_platform(&self, file: u32, reference: &Ref) -> bool {
        let Some(qualifier) = reference.qualifier.as_deref() else {
            // Top-level statements declare `Program` without writing it.
            return reference.name == *"Program" && {
                let mut own: Ids = self
                    .types_by_name
                    .get("Program")
                    .into_iter()
                    .flatten()
                    .copied()
                    .collect();
                !self.retain_seen(file, &mut own)
            };
        };
        if !matches!(reference.kind, RefKind::Call | RefKind::Value) {
            return false;
        }
        if matches!(
            qualifier,
            "bool"
                | "byte"
                | "char"
                | "decimal"
                | "double"
                | "float"
                | "int"
                | "long"
                | "object"
                | "sbyte"
                | "short"
                | "string"
                | "uint"
                | "ulong"
                | "ushort"
        ) {
            return true;
        }
        let head = qualifier.split(['.', '[', '(', '?']).next().unwrap_or("");
        self.is_page_value(file, head)
            && !self.is_extension(&reference.name)
            && self.members(self.base[file as usize], head).is_empty()
            && !matches!(
                self.enclosing_field_type(file, reference.scope, head),
                Some(Some(_))
            )
            && self
                .binding(file, reference.scope, head, reference.line, reference.byte)
                .is_none()
    }

    /// What a name in the form `form` means (`src/extract/razor.rs`).
    pub(super) fn razor_name(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        form: &str,
        name: &str,
    ) -> Outcome {
        let path = self.input.files[file as usize].path.as_str();
        let (form, rest) = form.split_once(':').unwrap_or((form, ""));
        let (found, sure) = match form {
            "view" => self.view_from(path, name),
            "layout" | "layouts" => {
                let (found, sure) = if path.ends_with("_ViewStart.cshtml") {
                    (self.started_layouts(file, name), true)
                } else {
                    self.view_from(path, name)
                };
                (found, sure && form == "layout")
            }
            // The view of a view component has no layout.
            "above" | "around" if path.contains("/Components/") => (Ids::new(), true),
            "above" => self.layouts(file),
            "around" => {
                let (found, sure) = self.layouts(file);
                (found, sure && self.is_action_view(file))
            }
            "section" => {
                let (layouts, sure) = self.layouts(file);
                let places = layouts
                    .iter()
                    .filter_map(|&layout| {
                        let layout = self.symbols[layout as usize].file;
                        let surface = self.surface(layout)?;
                        let local = surface.symbols.iter().position(|symbol| {
                            symbol.signature.starts_with("section ")
                                && symbol.name.eq_ignore_ascii_case(name)
                        })?;
                        Some(self.base[layout as usize] + local as u32)
                    })
                    .collect();
                (places, sure)
            }
            "page" => (self.page_file(path, rest, name).into_iter().collect(), true),
            "asset" => return self.web_asset(file, name),
            "self" => (self.razor_class(file).into_iter().collect(), true),
            "own" => (
                path.strip_suffix(".cs")
                    .and_then(|path| self.view_at(path))
                    .into_iter()
                    .collect(),
                true,
            ),
            "handler" => {
                let (area, page) = rest.split_once(':').unwrap_or(("-", rest));
                let page = if page.is_empty() {
                    self.razor_class(file)
                } else {
                    self.page_file(path, area, page)
                };
                let found = page.map(|page| self.page_handler(page, name));
                (found.unwrap_or_default(), true)
            }
            "action" => self.action(file, rest, name),
            // `OnSaveClick="Reload"` of a component: a method, or the text of a string parameter.
            "member" => {
                let Some(class) = self.razor_class(file) else {
                    return Outcome::External;
                };
                let (tag, parameter) = rest.split_once(':').unwrap_or((rest, ""));
                let types = self.resolve_type(file, imports, Some(0), tag);
                let declared = types
                    .iter()
                    .flat_map(|(types, _)| types)
                    .find_map(|&class| {
                        self.declaring_types(class)
                            .iter()
                            .find_map(|&owner| self.field_types.get(&(owner, parameter)))
                    });
                match declared {
                    Some(&"string") => (Ids::new(), true),
                    Some(_) => (self.members(class, name), true),
                    None => (self.members(class, name), false),
                }
            }
            // `<Header>` inside `<Card>` is the parameter `Header` of `Card`, if it has one.
            "tag" => {
                let parent = self.resolve_type(file, imports, Some(0), rest);
                let parameter = parent.iter().flat_map(|(types, _)| types).any(|&class| {
                    let owners = self.declaring_types(class);
                    owners
                        .iter()
                        .any(|&owner| self.field_types.contains_key(&(owner, name)))
                });
                if parameter {
                    return Outcome::External;
                }
                return self
                    .resolve_type(file, imports, Some(0), name)
                    .map_or(Outcome::External, |(types, confidence)| {
                        pick(&types, confidence)
                    });
            }
            "helper" => {
                let name = format!("{name}TagHelper");
                // `@addTagHelper` decides whether the view uses it.
                (self.classes_named(file, &name, false), false)
            }
            "component" => (self.view_component(file, name), true),
            "result" => (self.result_view(file, scope, name), true),
            _ => (Ids::new(), true),
        };
        if found.is_empty() || found.len() > MAX_DISPATCH {
            return Outcome::External;
        }
        let confidence = if sure && found.len() == 1 {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        Outcome::Targets(
            found
                .into_iter()
                .map(|target| (target, confidence))
                .collect(),
            confidence,
        )
    }
}
