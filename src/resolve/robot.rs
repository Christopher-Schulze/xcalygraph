//! The keyword that a Robot Framework step runs: of the own file, then of the resources it
//! imports, also through each other, then of the Python libraries. Names ignore case, blanks and
//! underscores, `Given` and its likes may stand in front, and `Select ${row} From List` takes
//! whatever stands in place of `${row}`.

use super::*;
use crate::extract::robot::{LIBRARY, key, variable_start};
use crate::extract::robot_words::{BUILT_IN, PREFIXES};

/// Libraries that Robot always takes from its own installation.
const STANDARD: [&str; 13] = [
    "BuiltIn",
    "Collections",
    "DateTime",
    "Dialogs",
    "Easter",
    "OperatingSystem",
    "Process",
    "Remote",
    "Reserved",
    "Screenshot",
    "String",
    "Telnet",
    "XML",
];

#[derive(Default)]
pub(super) struct Robot {
    files: HashMap<u32, RobotFile>,
    /// Keywords per Python file and class: many suites import the same library.
    libraries: Vec<Keywords>,
    /// Plain keywords of all files; nothing for a name that two of them define.
    known: HashMap<String, Option<u32>>,
}

#[derive(Default)]
struct RobotFile {
    /// `common` of `common.resource`, for `common.Open Store`.
    owner: String,
    resources: Vec<u32>,
    libraries: Vec<Library>,
    keywords: Keywords,
    variables: HashMap<String, u32>,
    /// The resources that are visible here, in the order of their imports.
    visible: std::sync::OnceLock<Vec<u32>>,
}

struct Library {
    owner: String,
    /// Place in [`Robot::libraries`].
    keywords: usize,
}

#[derive(Default)]
struct Keywords {
    plain: HashMap<String, u32>,
    embedded: Vec<Embedded>,
}

/// `Select ${row} From ${kind:long|short} List`
struct Embedded {
    symbol: u32,
    name: String,
    /// The texts around the arguments, in lower case.
    texts: Vec<String>,
    /// Set if an argument states a pattern of its own; compiled when the texts fit.
    pattern: Option<String>,
    compiled: std::sync::OnceLock<Option<regex::Regex>>,
}

/// A variable as an argument fits every pattern: its value is known at run time only.
const ANY_VARIABLE: &str = r"[$@&%]\{[^}]*\}";

impl Embedded {
    fn read(symbol: u32, name: &str) -> Option<Self> {
        let mut texts = Vec::new();
        let mut pattern = String::from("(?i)^");
        let mut own = false;
        let mut rest = name;
        while let Some(start) = rest.find("${") {
            let mut depth = 0usize;
            let end = rest[start..].char_indices().find_map(|(at, ch)| {
                match ch {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                (ch == '}' && depth == 0).then_some(start + at)
            })?;
            let before = &rest[..start];
            texts.push(before.to_lowercase());
            pattern.push_str(&regex::escape(before));
            match rest[start + 2..end].split_once(':') {
                // `${count: int}` states a type.
                Some((_, stated)) if !stated.starts_with(' ') => {
                    own = true;
                    pattern.push_str(&format!("(?:{stated}|{ANY_VARIABLE})"));
                }
                _ => pattern.push_str(".*?"),
            }
            rest = &rest[end + 1..];
        }
        if texts.is_empty() {
            return None;
        }
        texts.push(rest.to_lowercase());
        pattern.push_str(&regex::escape(rest));
        pattern.push('$');
        Some(Self {
            symbol,
            name: name.to_owned(),
            texts,
            pattern: own.then_some(pattern),
            compiled: std::sync::OnceLock::new(),
        })
    }

    fn matches(&self, name: &str) -> bool {
        let written = name;
        let name = name.to_lowercase();
        let (Some((first, middle)), Some(last)) = (self.texts.split_first(), self.texts.last())
        else {
            return false;
        };
        let Some(mut rest) = name.strip_prefix(first.as_str()) else {
            return false;
        };
        for text in &middle[..middle.len() - 1] {
            match rest.find(text.as_str()) {
                Some(at) => rest = &rest[at + text.len()..],
                None => return false,
            }
        }
        rest.ends_with(last.as_str())
            && self.pattern.as_ref().is_none_or(|pattern| {
                self.compiled
                    .get_or_init(|| regex::Regex::new(pattern).ok())
                    .as_ref()
                    .is_some_and(|pattern| pattern.is_match(written))
            })
    }
}

impl Keywords {
    fn add(&mut self, symbol: u32, name: &str) {
        match Embedded::read(symbol, name) {
            Some(embedded) => self.embedded.push(embedded),
            // The last definition of a name counts.
            None => drop(self.plain.insert(key(name), symbol)),
        }
    }

    /// A plain name wins, then the embedded one whose name the others match as well.
    fn find(&self, name: &str) -> Vec<u32> {
        if let Some(&plain) = self.plain.get(&key(name)) {
            return vec![plain];
        }
        narrowest(
            self.embedded
                .iter()
                .filter(|one| one.matches(name))
                .collect(),
        )
    }
}

fn narrowest(found: Vec<&Embedded>) -> Vec<u32> {
    let best: Vec<u32> = found
        .iter()
        .filter(|one| {
            found.iter().all(|other| {
                other.symbol == one.symbol || other.matches(&one.name) && !one.matches(&other.name)
            })
        })
        .map(|one| one.symbol)
        .collect();
    if best.len() == 1 {
        return best;
    }
    found.iter().map(|one| one.symbol).collect()
}

impl Index<'_> {
    fn robot(&self) -> &Robot {
        self.robot.get_or_init(|| {
            let mut robot = Robot::default();
            let mut libraries = HashMap::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) == Some(FileType::Robot)
                    && let Some(facts) = self.facts(file)
                {
                    let read = self.robot_read(file, facts, &mut robot.libraries, &mut libraries);
                    for (name, &symbol) in &read.keywords.plain {
                        robot
                            .known
                            .entry(name.clone())
                            .and_modify(|known| *known = None)
                            .or_insert(Some(symbol));
                    }
                    robot.files.insert(file, read);
                }
            }
            robot
        })
    }

    fn robot_read(
        &self,
        file: u32,
        facts: &Facts,
        libraries: &mut Vec<Keywords>,
        places: &mut HashMap<(u32, String), usize>,
    ) -> RobotFile {
        let stem = |path: &str| {
            let name = path.rsplit('/').next().unwrap_or(path);
            key(name.rsplit_once('.').map_or(name, |(stem, _)| stem))
        };
        let mut read = RobotFile {
            owner: stem(&self.input.files[file as usize].path),
            ..RobotFile::default()
        };
        for (at, symbol) in facts.symbols.iter().enumerate() {
            let id = self.base[file as usize] + at as u32;
            match symbol.kind() {
                SymKind::Var => {
                    read.variables.entry(key(&symbol.name)).or_insert(id);
                }
                // Nobody calls a test or a task.
                SymKind::Fn if symbol.flags & (facts::FLAG_TEST | facts::FLAG_ENTRY) == 0 => {
                    read.keywords.add(id, &symbol.name);
                }
                _ => {}
            }
        }
        for import in &facts.imports {
            let Some(target) = self.robot_import(file, import) else {
                continue;
            };
            if import.names.is_empty() {
                read.resources.push(target);
            } else if *import.names[0] == *LIBRARY {
                let spec = import.spec.trim_end_matches('/');
                let title = import.alias.as_deref().unwrap_or(spec);
                let title = title.rsplit('/').next().unwrap_or(title);
                let title = title.strip_suffix(".py").unwrap_or(title);
                let class = spec.strip_suffix(".py").unwrap_or(spec);
                let class = class.rsplit(['/', '.']).next().unwrap_or(class);
                let place = *places.entry((target, class.to_owned())).or_insert_with(|| {
                    libraries.push(self.robot_library(target, class));
                    libraries.len() - 1
                });
                read.libraries.push(Library {
                    owner: key(title),
                    keywords: place,
                });
            }
        }
        read
    }

    pub(super) fn robot_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            match self.robot_import(file, import) {
                Some(target) => {
                    imports.file(target);
                    let module = self.module_of(target);
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None if !import.spec.contains(['/', '$', '%']) => {
                    imports.externals.push(import.spec.to_string());
                }
                None => {}
            }
        }
    }

    /// The file that a setting imports: next to the file, from the root, or the only file of the
    /// tree with that path behind some folder of the Python path.
    fn robot_import(&self, file: u32, import: &crate::domain::facts::Import) -> Option<u32> {
        let path = &self.input.files[file as usize].path;
        let folder = modules::parent_dir(path);
        let spec = import
            .spec
            .replace("${/}", "/")
            .replace("${CURDIR}/", "")
            .replace('\\', "/");
        let (spec, from_root) = match spec.strip_prefix("${EXECDIR}/") {
            Some(rest) => (rest.to_owned(), true),
            None => (spec, false),
        };
        if spec.contains(['$', '%', '{']) || spec.starts_with('/') {
            return None;
        }
        let library = !import.names.is_empty() && *import.names[0] == *LIBRARY;
        if library && STANDARD.contains(&spec.as_str()) {
            return None;
        }
        let mut wanted = Vec::new();
        if library && !spec.ends_with(".py") && !spec.contains('/') {
            // `shop.Store`: a module, or a class inside one.
            let module = spec.replace('.', "/");
            wanted.push(format!("{module}.py"));
            wanted.push(format!("{module}/__init__.py"));
            if let Some((module, _)) = module.rsplit_once('/') {
                wanted.push(format!("{module}.py"));
            }
        } else if spec.ends_with('/') {
            wanted.push(format!("{spec}__init__.py"));
        } else {
            wanted.push(spec);
        }
        wanted
            .iter()
            .find_map(|wanted| {
                let beside = if from_root {
                    None
                } else {
                    joined(folder, wanted)
                };
                let found = beside
                    .into_iter()
                    .chain(joined("", wanted))
                    .find_map(|path| self.path_index.get(path.as_str()).copied());
                found.or_else(|| {
                    let tail = wanted.trim_start_matches("./");
                    if tail.starts_with("../") {
                        return None;
                    }
                    let name = tail.rsplit('/').next()?;
                    let mut files = self.name_index.get(name)?.iter().copied().filter(|&other| {
                        self.input.files[other as usize]
                            .path
                            .strip_suffix(tail)
                            .is_some_and(|before| before.ends_with('/'))
                    });
                    let only = files.next()?;
                    files.next().is_none().then_some(only)
                })
            })
            .filter(|&target| target != file)
    }

    /// The keywords of a Python file: the methods of the class called like the library or of the
    /// only class marked `@library`, else its functions.
    fn robot_library(&self, file: u32, name: &str) -> Keywords {
        let mut keywords = Keywords::default();
        let Some(facts) = self.facts(file) else {
            return keywords;
        };
        let marks = RobotMarks::read(facts);
        let classes =
            || {
                facts.symbols.iter().enumerate().filter(|(_, symbol)| {
                    symbol.kind() == SymKind::Class && symbol.parent.is_none()
                })
            };
        let class = classes()
            .find(|(_, class)| *class.name == *name)
            .or_else(|| {
                let mut marked = classes().filter(|(_, class)| marks.library(class.line).is_some());
                let only = marked.next()?;
                marked.next().is_none().then_some(only)
            });
        if class.is_none() {
            let path = &self.input.files[file as usize].path;
            let (folder, module) = path.rsplit_once('/').unwrap_or(("", path));
            let module = module.strip_suffix(".py").unwrap_or(module);
            if module == "__init__" {
                // `from .store import Store` in the package of the library
                let inside = |id: &&u32| {
                    let other = &self.input.files[self.symbols[**id as usize].file as usize].path;
                    other
                        .strip_prefix(folder)
                        .is_some_and(|rest| rest.starts_with('/') && rest.ends_with(".py"))
                };
                let mut known = self
                    .types_by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .filter(inside);
                if let (Some(&only), None) = (known.next(), known.next()) {
                    return self.robot_class(only);
                }
            } else if module != name {
                // `shop.Missing` names a class that the module `shop` does not have.
                return keywords;
            }
        }
        match class {
            Some((at, _)) => return self.robot_class(self.base[file as usize] + at as u32),
            None => {
                for (at, symbol) in facts.symbols.iter().enumerate() {
                    if symbol.kind() == SymKind::Fn
                        && symbol.parent.is_none()
                        && marks.exports(&symbol.name)
                        && let Some(name) = marks.keyword(symbol, true)
                    {
                        keywords.add(self.base[file as usize] + at as u32, name);
                    }
                }
            }
        }
        keywords
    }

    fn robot_class(&self, class: u32) -> Keywords {
        let mut keywords = Keywords::default();
        let file = self.symbols[class as usize].file;
        let Some(facts) = self.facts(file) else {
            return keywords;
        };
        let symbol = &facts.symbols[(class - self.base[file as usize]) as usize];
        // Robot asks a dynamic library for its names; those of PythonLibCore are decorated.
        let dynamic = ["DynamicCore", "HybridCore"]
            .iter()
            .any(|base| symbol.signature.contains(base));
        let automatic = !dynamic && RobotMarks::read(facts).library(symbol.line).unwrap_or(true);
        let members = self.robot_members(class, automatic);
        if members.contains_key("getkeywordnames") {
            return keywords;
        }
        let mut members: Vec<(u32, String)> = members.into_values().flatten().collect();
        members.sort_unstable();
        for (symbol, name) in members {
            keywords.add(symbol, &name);
        }
        keywords
    }

    /// Methods per attribute name, those of the class itself over the inherited ones.
    fn robot_members(&self, class: u32, automatic: bool) -> HashMap<String, Option<(u32, String)>> {
        let mut members = HashMap::default();
        for &owner in self.declaring_types(class).iter().rev() {
            let file = self.symbols[owner as usize].file;
            let Some(facts) = self.facts(file) else {
                continue;
            };
            let base = self.base[file as usize];
            let marks = RobotMarks::read(facts);
            for (at, symbol) in facts.symbols.iter().enumerate() {
                if symbol.parent == Some(owner - base) && symbol.kind().is_callable() {
                    let name = marks.keyword(symbol, automatic).map(str::to_owned);
                    members.insert(key(&symbol.name), name.map(|name| (base + at as u32, name)));
                }
            }
        }
        members
    }

    /// The keyword that a step names.
    pub(super) fn robot_keyword(&self, file: u32, name: &str) -> Outcome {
        let robot = self.robot();
        let Some(here) = robot.files.get(&file) else {
            return Outcome::Unresolved;
        };
        // `Given the shop is open`
        let stripped = PREFIXES.iter().find_map(|prefix| {
            let start = name.get(..prefix.len())?;
            let rest = &name[prefix.len()..];
            (start.to_lowercase() == **prefix && rest.starts_with(char::is_whitespace))
                .then_some(rest.trim_start())
        });
        for name in stripped.into_iter().chain([name]) {
            let mut found = robot.find(file, here, name);
            found.sort_unstable();
            found.dedup();
            match found.as_slice() {
                [] => {}
                [only] => return exact(*only),
                // Robot refuses a name that two files define.
                _ => return Outcome::Ambiguous,
            }
        }
        // A resource can use keywords that only the suites around it import.
        for name in stripped.into_iter().chain([name]) {
            let name = key(name);
            if BUILT_IN.binary_search(&name.as_str()).is_err()
                && let Some(Some(only)) = robot.known.get(&name)
            {
                return pick(&[*only], Confidence::Inferred);
            }
        }
        Outcome::Unresolved
    }

    /// The row of a variables section that a `${NAME}` means.
    pub(super) fn robot_variable(&self, file: u32, name: &str) -> Outcome {
        let robot = self.robot();
        let Some(here) = robot.files.get(&file) else {
            return Outcome::Unresolved;
        };
        let visible = std::iter::once(&file).chain(robot.visible(file, here));
        let find = |name: &str| {
            let name = key(name);
            visible
                .clone()
                .find_map(|other| robot.files.get(other)?.variables.get(&name).copied())
        };
        let found = find(name).or_else(|| find(variable_start(name)));
        found.map_or(Outcome::Unresolved, exact)
    }
}

impl Robot {
    fn visible<'s>(&'s self, file: u32, here: &'s RobotFile) -> &'s [u32] {
        here.visible.get_or_init(|| {
            let mut order = vec![file];
            let mut seen: HashSet<u32> = [file].into_iter().collect();
            let mut at = 0;
            while let Some(&next) = order.get(at) {
                at += 1;
                for &resource in self
                    .files
                    .get(&next)
                    .map_or(&[][..], |file| &file.resources)
                {
                    if seen.insert(resource) {
                        order.push(resource);
                    }
                }
            }
            order.split_off(1)
        })
    }

    fn find(&self, file: u32, here: &RobotFile, name: &str) -> Vec<u32> {
        let own = here.keywords.find(name);
        if !own.is_empty() {
            return own;
        }
        let resources: Vec<&RobotFile> = self
            .visible(file, here)
            .iter()
            .filter_map(|resource| self.files.get(resource))
            .collect();
        let found = best(resources.iter().map(|resource| &resource.keywords), name);
        if !found.is_empty() {
            return found;
        }
        let libraries = || {
            std::iter::once(here)
                .chain(resources.iter().copied())
                .flat_map(|file| &file.libraries)
        };
        let found = best(
            libraries().map(|library| &self.libraries[library.keywords]),
            name,
        );
        if !found.is_empty() {
            return found;
        }
        // `common.Open Store`; a name can hold more than one dot.
        name.match_indices('.').fold(Vec::new(), |found, (at, _)| {
            if !found.is_empty() {
                return found;
            }
            let owner = key(&name[..at]);
            let keyword = &name[at + 1..];
            best(
                resources
                    .iter()
                    .filter(|resource| resource.owner == owner)
                    .map(|resource| &resource.keywords)
                    .chain(
                        libraries()
                            .filter(|library| library.owner == owner)
                            .map(|library| &self.libraries[library.keywords]),
                    ),
                keyword,
            )
        })
    }
}

/// Plain names of any owner win over embedded ones.
fn best<'k>(owners: impl Iterator<Item = &'k Keywords> + Clone, name: &str) -> Vec<u32> {
    let key = key(name);
    let plain: Vec<u32> = owners
        .clone()
        .filter_map(|owner| owner.plain.get(&key).copied())
        .collect();
    if !plain.is_empty() {
        return plain;
    }
    narrowest(
        owners
            .flat_map(|owner| &owner.embedded)
            .filter(|one| one.matches(name))
            .collect(),
    )
}

/// A path relative to a folder; nothing above the root.
fn joined(folder: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// The decorators of a Python library (`src/extract/robot.rs` reads them).
struct RobotMarks<'a> {
    lines: HashMap<u32, (&'a str, &'a str)>,
    /// Whether methods without a decorator count.
    automatic: bool,
    /// The names of `__all__`.
    exported: Option<Vec<&'a str>>,
}

impl<'a> RobotMarks<'a> {
    fn read(facts: &'a Facts) -> Self {
        let mut marks = Self {
            lines: HashMap::default(),
            automatic: true,
            exported: None,
        };
        for line in facts
            .source_identity(SourceIdentityKind::RobotLibrary, 0)
            .unwrap_or_default()
            .lines()
        {
            let mut parts = line.split('\t');
            let (Some(at), Some(mark)) = (parts.next(), parts.next()) else {
                continue;
            };
            if mark == "manual" {
                marks.automatic = false;
            } else if mark == "all" {
                marks.exported = Some(parts.next().unwrap_or_default().split(',').collect());
            } else if let Ok(at) = at.parse() {
                marks
                    .lines
                    .insert(at, (mark, parts.next().unwrap_or_default()));
            }
        }
        marks
    }

    fn exports(&self, name: &str) -> bool {
        self.exported
            .as_ref()
            .is_none_or(|exported| exported.contains(&name))
    }

    /// Whether a class is marked `@library`, and if so whether plain methods count.
    fn library(&self, line: u32) -> Option<bool> {
        match self.lines.get(&line) {
            Some(("library", automatic)) => Some(*automatic == "auto"),
            _ => None,
        }
    }

    fn keyword(
        &self,
        symbol: &'a crate::domain::facts::Symbol,
        automatic: bool,
    ) -> Option<&'a str> {
        match self.lines.get(&symbol.line) {
            Some(("keyword", "")) => Some(&symbol.name),
            Some(("keyword", name)) => Some(name),
            Some(("not", _)) => None,
            _ if automatic && self.automatic && !symbol.name.starts_with('_') => Some(&symbol.name),
            _ => None,
        }
    }
}
