//! Names that EJS and Express look up (`src/extract/ejs.rs`): views in the folders of their
//! application, includes beside the template, layouts, functions of `app.locals`, and the
//! functions of the scripts that share a page.

use super::*;

/// Templates of one page that are looked at.
const MOST_PARTS: usize = 64;

/// What the scripts and templates of the tree state for views.
#[derive(Default)]
pub(super) struct Ejs<'a> {
    applications: Vec<Application<'a>>,
    /// A script uses ejs-mate, whose templates name their `layout()`.
    mate: bool,
    /// What a template shows: its includes and its layouts, whose scripts run on the same page.
    parts: HashMap<u32, Ids>,
    /// The templates that include one.
    wholes: HashMap<u32, Ids>,
    /// The scripts of the site that a template loads.
    scripts: HashMap<u32, Ids>,
    /// Functions of `locals` by their path: `format.price`.
    locals: HashMap<&'a str, Ids>,
    /// Values that a render call or an include hands to a template; `...` for unknown ones.
    handed: HashMap<u32, Vec<&'a str>>,
    /// The layouts around a view.
    around: HashMap<u32, Ids>,
    /// Templates with their number of server declarations and the places of browser code.
    browser: HashMap<u32, (u32, Vec<std::ops::Range<u32>>)>,
}

#[derive(Default)]
struct Application<'a> {
    file: u32,
    /// `admin` of `const admin = express()`.
    name: &'a str,
    /// Folders of `app.set('views', ..)`; nothing for the default.
    views: Vec<String>,
    /// A setting that the reader cannot follow.
    unknown: bool,
    /// Set more than once: which setting holds depends on the run.
    changed: bool,
    /// Several folders: only then EJS looks for includes there, too.
    listed: bool,
    engine: Option<&'a str>,
    layout: Option<&'a str>,
    /// Express-ejs-layouts puts the layout around every view.
    layouts: bool,
}

/// Views that a name means and whether that is certain.
type Views = (Ids, Confidence);

fn folder(path: &str) -> &str {
    path.rfind('/').map_or("", |end| &path[..=end])
}

/// The folders around a path from the inside out, the root last.
fn folders(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(folder(path)), |inner| {
        (!inner.is_empty()).then(|| folder(&inner[..inner.len() - 1]))
    })
}

impl<'a> Index<'a> {
    fn ejs(&self) -> &Ejs<'a> {
        self.ejs.get_or_init(|| self.read_ejs())
    }

    pub(super) fn is_ejs(&self, file: u32) -> bool {
        self.input.files[file as usize].file_type == Some(FileType::Ejs)
    }

    fn ejs_path(&self, file: u32) -> &'a str {
        self.input.files[file as usize].path.as_str()
    }

    fn ejs_lines(&self, file: u32) -> impl Iterator<Item = [&'a str; 4]> {
        let lines = self
            .surface(file)
            .and_then(|surface| surface.source_identity(SourceIdentityKind::EjsViews, 0));
        lines.unwrap_or("").lines().map(|line| {
            let mut parts = line.splitn(4, '\t');
            std::array::from_fn(|_| parts.next().unwrap_or(""))
        })
    }

    fn read_ejs(&self) -> Ejs<'a> {
        let mut ejs = Ejs::default();
        let files = 0..self.input.files.len() as u32;
        for file in files.clone().filter(|&file| !self.is_ejs(file)) {
            self.ejs_applications(file, &mut ejs);
        }
        for file in files {
            for [form, name, value, own] in self.ejs_lines(file) {
                match form {
                    "local" => {
                        let line = value.parse().unwrap_or(0);
                        let last = name.rsplit('.').next().unwrap_or(name);
                        let named = self.by_name.get(last).into_iter().flatten();
                        let found = named.copied().find(|&symbol| {
                            let symbol = &self.symbols[symbol as usize];
                            symbol.file == file && symbol.line == line
                        });
                        ejs.locals.entry(name).or_default().extend(found);
                    }
                    "browser" => {
                        let places = name.parse().map(|count| {
                            // `browser\tCOUNT\tSTART-END,START-END`
                            let ranges = value.split(',').filter_map(|range| {
                                let (start, end) = range.split_once('-')?;
                                Some(start.parse().ok()?..end.parse().ok()?)
                            });
                            (count, ranges.collect())
                        });
                        ejs.browser.extend(places.ok().map(|places| (file, places)));
                    }
                    "script" => {
                        let found = self.ejs_script(file, name);
                        ejs.scripts.entry(file).or_default().extend(found);
                    }
                    // `render\tAPPLICATION\tVIEW\tLAYOUT`
                    "render" => self.ejs_rendered(&mut ejs, file, name, value, own),
                    // `hand\tAPPLICATION\tVIEW\tKEY`
                    "hand" => {
                        for view in self.ejs_view(&ejs, file, name, value).0 {
                            ejs.handed.entry(view).or_default().push(own);
                        }
                    }
                    "given" => {
                        for view in self.ejs_include(&ejs, file, "include", name).0 {
                            ejs.handed.entry(view).or_default().push(value);
                        }
                    }
                    "include" | "layout" | "partial" => {
                        for target in self.ejs_include(&ejs, file, form, name).0 {
                            insert(&mut ejs.parts, file, target);
                            if form != "layout" {
                                insert(&mut ejs.wholes, target, file);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        ejs
    }

    /// The applications that a script sets up.
    fn ejs_applications(&self, file: u32, ejs: &mut Ejs<'a>) {
        let own = folder(self.ejs_path(file));
        let mut found: Vec<Application<'a>> = Vec::new();
        let mut layouts = false;
        for [form, name, value, _] in self.ejs_lines(file) {
            if form == "kind" {
                layouts |= name == "express-ejs-layouts";
                ejs.mate |= name == "ejs-mate";
                continue;
            }
            if !matches!(form, "app" | "views" | "list" | "engine" | "layout") {
                continue;
            }
            let at = found.iter().position(|it| it.name == name);
            let at = at.unwrap_or_else(|| {
                found.push(Application {
                    file,
                    name,
                    ..Application::default()
                });
                found.len() - 1
            });
            let application = &mut found[at];
            match form {
                "views" | "list" if value == "?" => application.unknown = true,
                "views" | "list" => {
                    // `//views` starts at the folder of the script, `views` at the root.
                    let place = match value.strip_prefix("//") {
                        Some(rest) => format!("{own}{}", rest.trim_start_matches('/')),
                        None => value.trim_start_matches('/').to_owned(),
                    };
                    let place = normalize_path(&place);
                    application.changed |=
                        form == "views" && application.views.iter().any(|known| *known != place);
                    application.views.push(place);
                    application.listed |= form == "list";
                }
                "engine" => {
                    application.changed |= application.engine.is_some_and(|known| known != value);
                    application.engine = Some(value);
                }
                "layout" => application.layout = Some(value),
                _ => {}
            }
        }
        for application in &mut found {
            application.layouts = layouts;
        }
        ejs.applications.extend(found);
    }

    /// Notes the layout that express-ejs-layouts puts around a view.
    fn ejs_rendered(&self, ejs: &mut Ejs<'a>, file: u32, name: &str, view: &str, own: &'a str) {
        let applications = self.ejs_around(ejs, file, name).0;
        let Some(application) = applications.first().map(|&at| &ejs.applications[at]) else {
            return;
        };
        let layout = match own {
            "" => application.layout.unwrap_or("layout"),
            own => own,
        };
        if !application.layouts || matches!(layout, "-" | "?") {
            return;
        }
        let layouts = self.ejs_view(ejs, file, name, layout).0;
        for view in self.ejs_view(ejs, file, name, view).0 {
            for &layout in layouts.iter().filter(|&&layout| layout != view) {
                insert(&mut ejs.around, view, layout);
                insert(&mut ejs.parts, view, layout);
            }
        }
    }

    /// The applications that a script belongs to: its own ones, those of the innermost folder
    /// around it, then the nearest other one, which is certain if there is no other choice.
    fn ejs_around(&self, ejs: &Ejs<'a>, file: u32, name: &str) -> (Vec<usize>, Confidence) {
        let path = self.ejs_path(file);
        let all = || ejs.applications.iter().enumerate();
        let own: Vec<usize> = all()
            .filter(|(_, it)| it.file == file && (name.is_empty() || it.name == name))
            .map(|(at, _)| at)
            .collect();
        // An application without settings can be set up elsewhere.
        let stated = |it: &Application<'_>| {
            !it.views.is_empty() || it.unknown || it.engine.is_some() || it.layouts
        };
        if own.iter().any(|&at| stated(&ejs.applications[at])) {
            return (own, Confidence::Exact);
        }
        let place = |it: &Application<'_>| folder(self.ejs_path(it.file));
        let deepest = all()
            .filter(|(_, it)| stated(it) && path.starts_with(place(it)))
            .map(|(_, it)| place(it).len())
            .max();
        if let Some(deepest) = deepest {
            let around = all().filter(|(_, it)| {
                stated(it) && path.starts_with(place(it)) && place(it).len() == deepest
            });
            return (around.map(|(at, _)| at).collect(), Confidence::Exact);
        }
        if !own.is_empty() {
            return (own, Confidence::Exact);
        }
        let shared = |it: &Application<'_>| {
            let parts = place(it).split('/').zip(path.split('/'));
            parts.take_while(|(one, other)| one == other).count()
        };
        let known: Vec<usize> = all()
            .filter(|(_, it)| stated(it))
            .map(|(at, _)| at)
            .collect();
        let most = known.iter().map(|&at| shared(&ejs.applications[at])).max();
        let confidence = if known.len() == 1 {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        let near = known
            .into_iter()
            .filter(|&at| Some(shared(&ejs.applications[at])) == most);
        (near.collect(), confidence)
    }

    /// The files of a view that a script renders through the application `application`.
    fn ejs_view(&self, ejs: &Ejs<'a>, file: u32, application: &str, name: &str) -> Views {
        let (applications, mut confidence) = self.ejs_around(ejs, file, application);
        let mut found = Ids::new();
        let mut default = applications.is_empty();
        for application in applications.iter().map(|&at| &ejs.applications[at]) {
            let view = if application.views.is_empty() {
                let path = self.ejs_path(application.file);
                default |= application.unknown;
                self.ejs_default(path, name, application.engine)
            } else {
                let mut places = application.views.iter();
                places.find_map(|place| self.ejs_file(place, name, application.engine))
            };
            if application.unknown || application.changed {
                confidence = Confidence::Inferred;
            }
            if let Some(view) = view
                && !found.contains(&view)
            {
                found.push(view);
            }
        }
        if found.is_empty() && default {
            found.extend(self.ejs_default(self.ejs_path(file), name, None));
            if !ejs.applications.is_empty() {
                confidence = Confidence::Inferred;
            }
        }
        if found.len() > 1 {
            confidence = Confidence::Inferred;
        }
        (found, confidence)
    }

    /// A view in the folder `views`, where Express looks without a setting.
    fn ejs_default(&self, path: &str, name: &str, engine: Option<&str>) -> Option<u32> {
        folders(path).find_map(|around| self.ejs_file(&format!("{around}views"), name, engine))
    }

    fn ejs_file(&self, place: &str, name: &str, engine: Option<&str>) -> Option<u32> {
        let base = if place.is_empty() {
            name.to_owned()
        } else {
            format!("{place}/{name}")
        };
        let find = |path: String| self.path_index.get(normalize_path(&path).as_str()).copied();
        if name.ends_with(".ejs") {
            return find(base);
        }
        let engine = engine.unwrap_or("ejs");
        find(format!("{base}.{engine}")).or_else(|| find(format!("{base}/index.{engine}")))
    }

    /// The applications whose folders hold a template.
    fn ejs_owners(&self, ejs: &Ejs<'a>, template: u32) -> Vec<usize> {
        let path = self.ejs_path(template);
        let holds = |it: &Application<'a>| {
            if it.views.is_empty() {
                let own = folder(self.ejs_path(it.file));
                return folders(path).any(|around| {
                    around
                        .strip_suffix("views/")
                        .is_some_and(|base| own.starts_with(base))
                });
            }
            it.views.iter().any(|place| {
                path.strip_prefix(place.as_str())
                    .is_some_and(|rest| place.is_empty() || rest.starts_with('/'))
            })
        };
        let all = ejs.applications.iter().enumerate();
        all.filter(|(_, it)| holds(it)).map(|(at, _)| at).collect()
    }

    fn ejs_include(&self, ejs: &Ejs<'a>, file: u32, form: &str, name: &str) -> Views {
        let last = name.rsplit('/').next().unwrap_or(name);
        let named = if last.contains('.') {
            name.to_owned()
        } else {
            format!("{name}.ejs")
        };
        let find = |place: &str| {
            let path = normalize_path(&format!("{place}{named}"));
            self.path_index.get(path.as_str()).copied()
        };
        let one = |file: u32| (Ids::from_slice(&[file]), Confidence::Exact);
        let own = folder(self.ejs_path(file));
        // `/head` starts at a folder that only the code around knows.
        if named.starts_with('/') || form == "layout" && !ejs.mate {
            return (Ids::new(), Confidence::Exact);
        }
        if let Some(found) = find(own) {
            return one(found);
        }
        // Hexo looks for a partial in the `layout` folder of the theme.
        if form == "partial" {
            let theme = own.rfind("layout/").and_then(|end| find(&own[..end + 7]));
            return theme.map_or((Ids::new(), Confidence::Exact), one);
        }
        let mut found = Ids::new();
        for application in self.ejs_owners(ejs, file) {
            let application = &ejs.applications[application];
            if !(application.listed || form == "layout") {
                continue;
            }
            let mut places = application.views.iter();
            let view = places.find_map(|place| find(&format!("{place}/")));
            if let Some(view) = view
                && !found.contains(&view)
            {
                found.push(view);
            }
        }
        let confidence = if found.len() > 1 {
            Confidence::Inferred
        } else {
            Confidence::Exact
        };
        (found, confidence)
    }

    /// The file of `js/page.js` in a folder that the site serves; `page.js` stands for the
    /// `page.min.js` that is made of it.
    fn ejs_script(&self, file: u32, name: &str) -> Option<u32> {
        let source = name
            .strip_suffix(".min.js")
            .map(|name| format!("{name}.js"));
        folders(self.ejs_path(file)).find_map(|around| {
            ["", "public/", "static/", "assets/", "dist/"]
                .into_iter()
                .find_map(|served| {
                    [source.as_deref(), Some(name)]
                        .into_iter()
                        .flatten()
                        .find_map(|name| {
                            let path = format!("{around}{served}{name}");
                            self.path_index.get(path.as_str()).copied()
                        })
                })
        })
    }

    /// What a name in the form `form` means.
    pub(super) fn ejs_name(&self, file: u32, form: &str, name: &str) -> Outcome {
        let ejs = self.ejs();
        let (found, confidence) = match form.split_once(':') {
            Some((_, application)) => self.ejs_view(ejs, file, application, name),
            None if form == "around" => (
                ejs.around.get(&file).cloned().unwrap_or_default(),
                Confidence::Exact,
            ),
            None => self.ejs_include(ejs, file, form, name),
        };
        let nodes = self.symbols.len() as u32;
        let targets: Targets = found
            .into_iter()
            .filter(|&found| found != file)
            .map(|found| (nodes + found, confidence))
            .collect();
        if targets.is_empty() {
            Outcome::External
        } else {
            Outcome::Targets(targets, confidence)
        }
    }

    /// Corrects what the JavaScript rules say: a template is one program on the server and one in
    /// the browser, and each sees its own declarations. A call that names none of them reaches a
    /// function of `locals` or of a script of the page.
    pub(super) fn ejs_program(&self, file: u32, reference: &Ref, outcome: Outcome) -> Outcome {
        let ejs = self.ejs();
        let Some((server, ranges)) = ejs.browser.get(&file) else {
            return outcome;
        };
        let browser = ranges.iter().any(|range| range.contains(&reference.byte));
        let base = self.base[file as usize];
        let sees = |symbol: u32| {
            let own = self
                .symbols
                .get(symbol as usize)
                .is_none_or(|symbol| symbol.file == file);
            !own || symbol >= self.symbols.len() as u32 || (symbol - base >= *server) == browser
        };
        let bare = reference.kind == RefKind::Call && reference.qualifier.is_none();
        let kept = match &outcome {
            Outcome::Targets(targets, _) => targets.iter().all(|&(target, _)| {
                let own = self
                    .symbols
                    .get(target as usize)
                    .is_some_and(|symbol| symbol.file == file);
                // Only an own declaration or an import names a function for sure.
                sees(target) && (own || !bare)
            }),
            _ => false,
        };
        if kept {
            return outcome;
        }
        let found = if reference.kind != RefKind::Call {
            None
        } else if browser {
            bare.then(|| self.ejs_page_function(ejs, file, &reference.name))
                .flatten()
        } else {
            self.ejs_helper(ejs, file, reference)
        };
        found.unwrap_or(match outcome {
            Outcome::Targets(..) => Outcome::External,
            outcome => outcome,
        })
    }

    /// A function of `app.locals` or `res.locals` that nothing in the template hides.
    fn ejs_helper(&self, ejs: &Ejs<'a>, file: u32, reference: &Ref) -> Option<Outcome> {
        let qualifier = reference.qualifier.as_deref().unwrap_or("");
        let path = qualifier.strip_prefix("locals").unwrap_or(qualifier);
        let path = path.trim_start_matches('.');
        let written = if path.is_empty() {
            reference.name.to_string()
        } else {
            format!("{path}.{}", reference.name)
        };
        let first = written.split('.').next().unwrap_or("");
        let bound = self.binding(file, reference.scope, first, reference.line, reference.byte);
        if bound.is_some() && !qualifier.starts_with("locals") {
            return None;
        }
        // What the render call or an include hands over comes first.
        let mut confidence = Confidence::Exact;
        for view in page(&ejs.wholes, file) {
            let handed = ejs.handed.get(&view).map_or(&[][..], |keys| keys);
            if handed.contains(&first) {
                return None;
            }
            if handed.contains(&"...") {
                confidence = Confidence::Inferred;
            }
        }
        let owners = self.ejs_owners(ejs, file);
        let mut found: Ids = ejs
            .locals
            .get(written.as_str())?
            .iter()
            .copied()
            .filter(|&symbol| {
                let holder = self.symbols[symbol as usize].file;
                let holders = self.ejs_around(ejs, holder, "").0;
                let apart = !owners.is_empty() && !holders.is_empty();
                !apart || holders.iter().any(|holder| owners.contains(holder))
            })
            .collect();
        self.retain_nearest(file, &mut found);
        match found.as_slice() {
            [] => None,
            &[only] => Some(Outcome::Targets(
                smallvec::smallvec![(only, confidence)],
                confidence,
            )),
            _ => Some(Outcome::Ambiguous),
        }
    }

    /// The only function of a name in the scripts of the page: of the templates that include this
    /// one, of all that these show, and of the files that they load.
    fn ejs_page_function(&self, ejs: &Ejs<'a>, file: u32, name: &str) -> Option<Outcome> {
        let mut views = page(&ejs.wholes, file);
        for view in views.clone() {
            for part in page(&ejs.parts, view) {
                if !views.contains(&part) && views.len() < MOST_PARTS {
                    views.push(part);
                }
            }
        }
        let shared: Ids =
            self.by_name
                .get(name)?
                .iter()
                .copied()
                .filter(|&at| {
                    let symbol = &self.symbols[at as usize];
                    let shown = views.contains(&symbol.file)
                        && ejs.browser.get(&symbol.file).is_some_and(|(server, _)| {
                            at - self.base[symbol.file as usize] >= *server
                        });
                    let loaded = views
                        .iter()
                        .filter_map(|view| ejs.scripts.get(view))
                        .any(|scripts| scripts.contains(&symbol.file));
                    (shown || loaded) && symbol.kind == SymKind::Fn && symbol.parent == NONE
                })
                .collect();
        match shared.as_slice() {
            &[only] => Some(Outcome::Targets(
                smallvec::smallvec![(only, Confidence::Inferred)],
                Confidence::Inferred,
            )),
            _ => None,
        }
    }
}

fn insert(links: &mut HashMap<u32, Ids>, from: u32, to: u32) {
    let known = links.entry(from).or_default();
    if !known.contains(&to) {
        known.push(to);
    }
}

/// A template and everything that the links reach from it.
fn page(links: &HashMap<u32, Ids>, file: u32) -> Ids {
    let mut page: Ids = smallvec::smallvec![file];
    let mut at = 0;
    while at < page.len() && page.len() < MOST_PARTS {
        for &next in links.get(&page[at]).into_iter().flatten() {
            if !page.contains(&next) {
                page.push(next);
            }
        }
        at += 1;
    }
    page
}
