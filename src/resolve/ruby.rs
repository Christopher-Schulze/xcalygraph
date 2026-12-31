//! Ruby: constants by the modules around them, methods of a class or of its objects, arguments.

use super::{
    Confidence, Ids, Imports, Index, MAX_DISPATCH, NONE, Outcome, Role, pick, pick_members,
};
use crate::domain::corpus::FileRecord;
use crate::domain::facts::{self, Binding, Facts, Ref, RefKind, SymKind, Symbol};
use crate::domain::filetype::FileType;
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;

/// Classes and modules by their full name, with every part that some file opens.
#[derive(Default)]
pub(super) struct RubyClasses<'a> {
    parts: HashMap<String, Ids>,
    /// The first part of the class a symbol is a part of.
    first: HashMap<u32, u32>,
    /// Methods and constants.
    members: HashMap<(u32, &'a str), Ids>,
    /// Names of attributes and delegators, which are no symbols.
    others: HashSet<&'a str>,
    /// Modules whose methods every example of the tests has.
    helpers: Vec<&'a str>,
    /// Classes that hand every method on, by their first part, and the class of the object
    /// behind them.
    forwards: Vec<(u32, u32, &'a str)>,
}

/// What stands below a class or a module.
#[derive(Default)]
pub(super) struct RubyBelow {
    classes: HashMap<u32, Ids>,
    above: HashMap<u32, Ids>,
    /// The methods that a class below declares again: in the program, and in its tests.
    methods: HashMap<u32, Ids>,
    tested: HashMap<u32, Ids>,
    /// What stands behind a class that hands every method on to another object.
    forwards: HashMap<u32, Ids>,
    helpers: Ids,
}

impl RubyBelow {
    /// [`Index::ruby_members`] of a class by its first part, without a name made on the way.
    fn members(&self, classes: &RubyClasses<'_>, class: u32, name: &str) -> Ids {
        let mut level: Ids = smallvec::smallvec![class];
        let mut visited = level.clone();
        loop {
            let found: Ids = level
                .iter()
                .filter_map(|&class| classes.members.get(&(class, name)))
                .flatten()
                .copied()
                .collect();
            if !found.is_empty() || level.is_empty() {
                return found;
            }
            let mut above = Ids::new();
            for class in &level {
                for &parent in self.above.get(class).into_iter().flatten() {
                    if !visited.contains(&parent) {
                        visited.push(parent);
                        above.push(parent);
                    }
                }
            }
            level = above;
        }
    }
}

/// Steps from one method that takes a block to the one that runs it, and methods looked at.
const MOST_STEPS: usize = 4;

/// More classes below, or more methods of a name, prove nothing.
const SEVERAL: usize = 64;
/// A name of more declarations is never looked up as the only one.
pub(super) const MOST_NAMED: usize = 1024;

/// Methods of one name that the blocks of one test file declare.
const MOST_ALONE: usize = 256;

/// Folders of programs that nothing loads but a `require` of their files.
const SCRIPTS: [&str; 12] = [
    "bench",
    "benchmark",
    "benchmarks",
    "bin",
    "demo",
    "demos",
    "example",
    "examples",
    "exe",
    "samples",
    "script",
    "scripts",
];

/// `bin` of `bin/run.rb`
fn top_folder(path: &str) -> &str {
    path.split_once('/').map_or("", |(folder, _)| folder)
}

/// Methods of every object: on an unknown one they are not the project's.
const CORE: [&str; 44] = [
    "abort",
    "alias_method",
    "at_exit",
    "autoload",
    "binding",
    "caller",
    "catch",
    "class_eval",
    "dup",
    "exec",
    "exit",
    "fail",
    "fork",
    "format",
    "gets",
    "hash",
    "inspect",
    "instance_eval",
    "instance_exec",
    "itself",
    "method",
    "methods",
    "open",
    "printf",
    "public_send",
    "putc",
    "rand",
    "refine",
    "respond_to?",
    "select",
    "send",
    "sleep",
    "spawn",
    "sprintf",
    "srand",
    "system",
    "tap",
    "test",
    "then",
    "throw",
    "to_s",
    "trap",
    "using",
    "warn",
];

/// `<<` of `rows << row`: numbers, texts and lists have these too, so nothing follows from the
/// name.
pub(super) fn is_sign(name: &str) -> bool {
    !name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
}

/// `def self.open`
pub(super) fn is_class_method(signature: &str) -> bool {
    signature
        .strip_prefix("def ")
        .and_then(|head| head.split(['(', ' ']).next())
        .is_some_and(|name| name.contains('.'))
}

/// `YAML` of `def YAML.load_row(a)`
fn constant_owner(signature: &str) -> Option<&str> {
    let head = signature.strip_prefix("def ")?.split(['(', ' ']).next()?;
    let (owner, _) = head.rsplit_once('.')?;
    owner
        .starts_with(|ch: char| ch.is_ascii_uppercase())
        .then_some(owner)
}

/// A file that a test runner starts, not one that helps the tests.
fn is_test_file(path: &str) -> bool {
    path.contains("spec_") || path.ends_with("_spec.rb") || path.ends_with("_test.rb")
}

/// Declares the methods that a class makes for each name in a constant of another file:
/// `HTTP::METHODS.each { |verb| define_method(verb.downcase) }`. A second call finds nothing left.
pub fn declare_made(files: &[FileRecord], facts: &mut [Option<Box<Facts>>]) {
    let ruby = |file: &FileRecord| file.file_type == Some(FileType::Ruby);
    let made = |binding: &Binding| binding.name.starts_with(facts::RUBY_MADE);
    let mut lists: HashMap<&'static str, &'static str> = HashMap::default();
    let mut waiting = Vec::new();
    for (index, (file, facts)) in files.iter().zip(facts.iter()).enumerate() {
        let Some(facts) = facts.as_ref().filter(|_| ruby(file)) else {
            continue;
        };
        for binding in &facts.bindings {
            if let Some(constant) = binding.name.as_str().strip_prefix(facts::RUBY_NAME_LIST) {
                lists.entry(constant).or_insert(binding.type_name.as_str());
            }
        }
        if facts.bindings.iter().any(made) {
            waiting.push(index);
        }
    }
    for index in waiting {
        let Some(facts) = &mut facts[index] else {
            continue;
        };
        let (sites, kept) = std::mem::take(&mut facts.bindings)
            .into_iter()
            .partition(|binding| made(binding));
        facts.bindings = kept;
        for site in sites {
            declare_listed(facts, &site, &lists);
        }
    }
}

fn declare_listed(facts: &mut Facts, site: &Binding, lists: &HashMap<&'static str, &'static str>) {
    let Some(constant) = site.name.as_str().strip_prefix(facts::RUBY_MADE) else {
        return;
    };
    let Some(how) = facts::RubyMade::read(site.type_name.as_str()) else {
        return;
    };
    // `METHODS` in `module Shop; class Api` is `Shop::Api::METHODS`, `Shop::METHODS` or `METHODS`.
    let mut around: Vec<&str> = Vec::new();
    let mut scope = site.scope;
    while let Some(symbol) = scope.and_then(|scope| facts.symbols.get(scope as usize)) {
        around.push(symbol.name.as_str());
        scope = symbol.parent;
    }
    around.reverse();
    let found = (0..=around.len()).rev().find_map(|depth| {
        let mut path = around[..depth].join("::");
        if depth > 0 {
            path.push_str("::");
        }
        path.push_str(constant);
        lists.get(path.as_str())
    });
    let owner = site
        .scope
        .and_then(|scope| facts.symbols.get(scope as usize))
        .map_or_else(Name::default, |symbol| symbol.name);
    let mut names: Vec<String> = found
        .into_iter()
        .flat_map(|names| names.split(' '))
        .filter_map(|name| how.name(name))
        .collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        if !how.block.is_empty() {
            facts.bindings.push(Binding {
                scope: u32::try_from(facts.symbols.len()).ok(),
                name: facts::RUBY_BLOCK_USE.into(),
                type_name: how.block.into(),
                ..site.clone()
            });
        }
        facts.symbols.push(Symbol {
            kind: Some(SymKind::Method),
            signature: how.signature_of(&name).into(),
            name: name.into(),
            parent: site.scope,
            owner,
            line: site.line,
            end_line: site.line,
            exported: true,
            ..Symbol::default()
        });
    }
}

impl<'a> Index<'a> {
    fn ruby_classes(&self) -> &RubyClasses<'a> {
        self.ruby.get_or_init(|| {
            let mut classes = RubyClasses::default();
            for (file, surface) in self.input.surfaces.iter().enumerate() {
                let Some(surface) = surface
                    .as_ref()
                    .filter(|_| self.file_type(file as u32) == Some(FileType::Ruby))
                else {
                    continue;
                };
                let names = surface.bindings.iter().map(|(name, _)| name.as_str());
                let others = names.filter_map(|name| name.strip_prefix(facts::RUBY_OTHER_NAME));
                classes.others.extend(others);
                for (name, scope) in &surface.bindings {
                    let name = name.as_str();
                    if let Some(module) = name.strip_prefix(facts::RUBY_TEST_HELPER) {
                        classes.helpers.push(module);
                    } else if let Some(class) = name.strip_prefix(facts::RUBY_FORWARD)
                        && let Some(scope) = scope
                    {
                        classes.forwards.push((file as u32, *scope, class));
                    }
                }
            }
            let mut members = Vec::new();
            for (id, symbol) in self.symbols.iter().enumerate() {
                if self.file_type(symbol.file) != Some(FileType::Ruby) {
                    continue;
                }
                let id = id as u32;
                if symbol.kind.is_type() {
                    let parts = classes.parts.entry(self.ruby_full_name(id)).or_default();
                    parts.push(id);
                    classes.first.insert(id, parts[0]);
                } else if symbol.parent != NONE {
                    members.push(id);
                }
            }
            for id in members {
                let symbol = &self.symbols[id as usize];
                if let Some(&class) = classes.first.get(&symbol.parent) {
                    classes
                        .members
                        .entry((class, symbol.name.as_str()))
                        .or_default()
                        .push(id);
                }
            }
            classes
        })
    }

    /// The methods or the constant `name` of a class: of any of its parts, else of the nearest class or module
    /// above it.
    pub(super) fn ruby_members(&self, class: u32, name: &str) -> Ids {
        let classes = self.ruby_classes();
        let Some(&first) = classes.first.get(&class) else {
            return self.ruby_beside(class, name);
        };
        let mut level: Ids = smallvec::smallvec![first];
        let mut visited = level.clone();
        while !level.is_empty() {
            let found: Ids = level
                .iter()
                .filter_map(|&class| classes.members.get(&(class, name)))
                .flatten()
                .copied()
                .collect();
            if !found.is_empty() {
                return found;
            }
            let mut above = Ids::new();
            for &class in &level {
                let parts = classes.parts.get(&self.ruby_full_name(class));
                for part in parts.into_iter().flatten() {
                    for parent in self.supertypes.get(part).into_iter().flatten() {
                        if let Some(&parent) = classes.first.get(parent)
                            && !visited.contains(&parent)
                        {
                            visited.push(parent);
                            above.push(parent);
                        }
                    }
                }
            }
            level = above;
        }
        Ids::new()
    }

    /// The class or module that a path names, also through `FileList = Rake::FileList`.
    pub(super) fn ruby_constant(&self, file: u32, scope: Option<u32>, path: &str) -> Option<Ids> {
        self.ruby_class_named(file, scope, path)
            .or_else(|| self.ruby_second_name(file, scope, path, 0))
    }

    /// Whether only scripts declare a class, `examples/row.rb`, which the file does not load.
    pub(super) fn ruby_of_scripts(&self, file: u32, name: &str) -> bool {
        let named = self.by_name.get(name).into_iter().flatten();
        let mut files = named
            .map(|&id| &self.symbols[id as usize])
            .filter(|symbol| {
                symbol.kind.is_type() && self.file_type(symbol.file) == Some(FileType::Ruby)
            })
            .map(|symbol| symbol.file)
            .peekable();
        files.peek().is_some()
            && files.all(|other| {
                SCRIPTS.contains(&top_folder(&self.input.files[other as usize].path))
                    && !self.ruby_loads(file, other)
            })
    }

    fn ruby_second_name(
        &self,
        file: u32,
        scope: Option<u32>,
        path: &str,
        depth: usize,
    ) -> Option<Ids> {
        let (space, name) = match path.rsplit_once("::") {
            Some((space, name)) => (Some(space), name),
            None => (None, path),
        };
        let constant = |&id: &u32| self.symbols[id as usize].kind == SymKind::Const;
        self.by_name.get(name)?.iter().find(|id| constant(id))?;
        let found = self.ruby_constants(file, scope, space, name)?;
        let &[constant] = found.as_slice() else {
            return None;
        };
        let symbol = &self.symbols[constant as usize];
        let (_, written) = symbol.signature.split_once(" = ")?;
        let is_path = written.starts_with(|ch: char| ch.is_ascii_uppercase())
            && written
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':'));
        if !is_path || depth >= MOST_STEPS {
            return None;
        }
        let around =
            (symbol.parent != NONE).then(|| symbol.parent - self.base[symbol.file as usize]);
        self.ruby_class_named(symbol.file, around, written)
            .or_else(|| self.ruby_second_name(symbol.file, around, written, depth + 1))
    }

    /// `Rack::Utils` as Ruby finds it: from the innermost module around the reference outwards.
    /// Every part of a class that several files open counts.
    fn ruby_class_named(&self, file: u32, scope: Option<u32>, path: &str) -> Option<Ids> {
        // `#7`, the class without a name around the method 7 of the file.
        if let Some(method) = path.strip_prefix('#').filter(|path| !path.contains('&')) {
            let method = self.base[file as usize] + method.parse::<u32>().ok()?;
            return Some(smallvec::smallvec![method]);
        }
        // A class without a name that includes several modules.
        if path.contains('&') {
            let parts = path.split('&');
            let found: Ids = parts
                .filter_map(|part| self.ruby_constant(file, scope, part))
                .flatten()
                .collect();
            return (!found.is_empty()).then_some(found);
        }
        let path = path.replace('.', "::");
        let path = path.strip_prefix("::").unwrap_or(&path);
        if !path.starts_with(|ch: char| ch.is_uppercase()) {
            return None;
        }
        let classes = self.ruby_classes();
        let mut around = scope.map_or(NONE, |scope| self.base[file as usize] + scope);
        while around != NONE && !self.symbols[around as usize].kind.is_type() {
            around = self.symbols[around as usize].parent;
        }
        let mut module = if around == NONE {
            String::new()
        } else {
            self.ruby_full_name(around)
        };
        // The program does not know what only its tests declare: `class String` in a spec that
        // adds a method.
        let own = self.input.files[file as usize].role;
        let seen = |parts: &Ids| -> Option<Ids> {
            let mut parts = parts.clone();
            if own != Role::Test {
                parts.retain(|&mut part| {
                    let part = self.symbols[part as usize].file;
                    self.input.files[part as usize].role != Role::Test
                });
            }
            // A class of `examples/` is none for the tests.
            parts.retain(|&mut part| self.ruby_loads(file, self.symbols[part as usize].file));
            (!parts.is_empty()).then_some(parts)
        };
        while !module.is_empty() {
            let inner = classes.parts.get(&format!("{module}::{path}"));
            if let Some(found) = inner.and_then(seen) {
                return Some(found);
            }
            module.truncate(module.rfind("::").unwrap_or(0));
        }
        classes.parts.get(path).and_then(seen)
    }

    /// The constant `LIMIT` of the modules around the reference, innermost first, or `Row::LIMIT`.
    fn ruby_value(&self, file: u32, reference: &Ref) -> Option<Ids> {
        let space = reference.qualifier.as_deref();
        self.ruby_constants(file, reference.scope, space, &reference.name)
    }

    fn ruby_constants(
        &self,
        file: u32,
        scope: Option<u32>,
        space: Option<&str>,
        name: &str,
    ) -> Option<Ids> {
        let constants = |class: u32| -> Ids {
            let mut found = self.ruby_members(class, name);
            found.retain(|&mut symbol| self.symbols[symbol as usize].kind == SymKind::Const);
            found
        };
        if let Some(path) = space {
            let class = *self.ruby_class_named(file, scope, path)?.first()?;
            return Some(constants(class)).filter(|found| !found.is_empty());
        }
        let mut around = self.base[file as usize] + scope?;
        loop {
            let symbol = &self.symbols[around as usize];
            if symbol.kind.is_type() {
                let found = constants(around);
                if !found.is_empty() {
                    return Some(found);
                }
            }
            if symbol.parent == NONE {
                return None;
            }
            around = symbol.parent;
        }
    }

    /// `Rack::Auth::Basic` of `module Rack; class Auth::Basic`.
    pub(super) fn ruby_full_name(&self, symbol: u32) -> String {
        let mut name = String::new();
        let mut at = symbol;
        while at != NONE {
            let symbol = &self.symbols[at as usize];
            if symbol.kind.is_type() {
                let written = symbol
                    .signature
                    .split_whitespace()
                    .nth(1)
                    .filter(|written| written.ends_with(&*symbol.name))
                    .unwrap_or(&symbol.name);
                name = if name.is_empty() {
                    written.to_owned()
                } else {
                    format!("{written}::{name}")
                };
            }
            at = symbol.parent;
        }
        name
    }

    /// The part of a class or module opened in several files that stands for it: the only one
    /// with `initialize`, else the only one with methods. The others open it around a nested class.
    fn ruby_main_part(&self, parts: &[u32]) -> Option<u32> {
        if parts.len() < 2 {
            return None;
        }
        let methods = |part: u32| {
            let own = &self.symbols[part as usize];
            let inside = self.symbols[part as usize + 1..].iter();
            inside
                .take_while(|symbol| symbol.file == own.file && symbol.line <= own.end_line)
                .filter(move |symbol| symbol.parent == part && symbol.kind.is_callable())
        };
        let only = |fits: &dyn Fn(u32) -> bool| {
            let mut fitting = parts.iter().copied().filter(|&part| fits(part));
            let first = fitting.next()?;
            fitting.next().is_none().then_some(first)
        };
        only(&|part| methods(part).any(|method| method.name == "initialize"))
            .or_else(|| only(&|part| methods(part).next().is_some()))
    }

    /// `Rack::Utils.escape(x)`: a method of the class itself, not of its objects, when both have it.
    pub(super) fn ruby_class_call(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let creates = reference.kind == RefKind::Call
            && reference
                .name
                .starts_with(|ch: char| ch.is_ascii_uppercase())
            && reference
                .qualifier
                .as_deref()
                .is_none_or(|path| path.starts_with(|ch: char| ch.is_ascii_uppercase()));
        if creates
            || matches!(
                reference.kind,
                RefKind::Type | RefKind::Implement | RefKind::Inherit
            )
        {
            let full = match reference.qualifier.as_deref() {
                Some(path) => format!("{path}::{}", reference.name),
                None => reference.name.to_string(),
            };
            let Some(mut found) = self.ruby_constant(file, reference.scope, &full) else {
                if let Some(constant) = self.ruby_value(file, reference) {
                    let arity = facts::NO_ARITY;
                    return Some(pick_members(self, constant, Confidence::Exact, arity));
                }
                return self
                    .ruby_of_scripts(file, &reference.name)
                    .then_some(Outcome::External);
            };
            // `Rack::Files` in a file that opens `Rack` says nothing about another part of it.
            let opened = reference.kind == RefKind::Type
                && found
                    .iter()
                    .any(|&part| self.symbols[part as usize].file == file);
            if !opened && let Some(main) = self.ruby_main_part(&found) {
                found = smallvec::smallvec![main];
            }
            // `Rack` of a hundred files that open it is a name around the constant meant.
            let parts = if reference.kind == RefKind::Type {
                1
            } else {
                4
            };
            // `FileList.new` of `FileList = Rake::FileList` uses that constant too.
            let second = match self.ruby_class_named(file, reference.scope, &full) {
                None => self.ruby_value(file, reference).unwrap_or_default(),
                Some(_) => Ids::new(),
            };
            // `extend Frozen` with `def new(..) super.freeze end`: the class makes its objects so.
            let made = match reference.kind {
                RefKind::Call => self.ruby_type_members(&found, "new"),
                _ => Ids::new(),
            };
            return (found.len() <= parts).then(|| {
                let made = made.iter().take(MAX_DISPATCH);
                let targets = found
                    .iter()
                    .chain(&second)
                    .map(|&part| (part, Confidence::Exact))
                    .chain(made.map(|&method| (method, Confidence::Inferred)))
                    .collect();
                Outcome::Targets(targets, Confidence::Exact)
            });
        }
        let path = reference.qualifier.as_deref()?;
        if reference.kind != RefKind::Call
            || reference.name == "new"
            || !path.starts_with(|ch: char| ch == ':' || ch.is_ascii_uppercase())
            || !path
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == ':')
        {
            return None;
        }
        let Some(classes) = self.ruby_constant(file, reference.scope, path) else {
            return self
                .ruby_on_constant(path, reference)
                .or_else(|| self.ruby_on_held(file, path, reference));
        };
        let mut members = self.ruby_type_members(&classes, &reference.name);
        let own = |symbol: u32| is_class_method(&self.symbols[symbol as usize].signature);
        if members.iter().any(|&member| own(member)) {
            members.retain(|&mut member| own(member));
        }
        if members.is_empty() {
            let (behind, _) = self.ruby_handed(&classes, &reference.name);
            if !behind.is_empty() {
                return Some(pick_members(
                    self,
                    behind,
                    Confidence::Inferred,
                    reference.arity,
                ));
            }
            return Some(
                self.ruby_on_constant(path, reference)
                    .unwrap_or(Outcome::Unresolved),
            );
        }
        Some(pick_members(
            self,
            members,
            Confidence::Exact,
            reference.arity,
        ))
    }

    /// `self.class.template` in a method: that of the class, also beside `def template`.
    pub(super) fn ruby_on_own_class(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        if reference.kind != RefKind::Call {
            return None;
        }
        let around = self.owner_type(file, reference.scope)?;
        let mut found: Ids = around
            .iter()
            .flat_map(|&class| self.members(class, &reference.name))
            .collect();
        found.retain(|&mut method| is_class_method(&self.symbols[method as usize].signature));
        (!found.is_empty()).then(|| self.ruby_own(file, found, reference.arity))
    }

    /// `EMPTY.size` of `EMPTY = Rows.instance`: a method of what the constant holds.
    fn ruby_on_held(&self, file: u32, path: &str, reference: &Ref) -> Option<Outcome> {
        let (space, name) = match path.rsplit_once("::") {
            Some((space, name)) => (Some(space), name),
            None => (None, path),
        };
        let found = self.ruby_constants(file, reference.scope, space, name)?;
        let &[constant] = found.as_slice() else {
            return None;
        };
        let symbol = &self.symbols[constant as usize];
        let (_, written) = symbol.signature.split_once(" = ")?;
        // `Rows.instance`, `Rows.new(1)`
        let call = written.split('(').next()?;
        let plain = call.contains('.')
            && call.starts_with(|ch: char| ch.is_ascii_uppercase())
            && call
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'.'));
        if !plain || !(written.len() == call.len() || written.ends_with(')')) {
            return None;
        }
        let binding = Binding {
            scope: (symbol.parent != NONE).then(|| symbol.parent - self.base[symbol.file as usize]),
            name: String::new().into(),
            type_name: format!("{call}()").into(),
            line: symbol.line,
            visibility: None,
            value_byte: facts::NO_BYTE,
            declared: false,
        };
        let imports = self.file_imports.get(symbol.file as usize)?;
        let (types, _) = self.binding_type(symbol.file, imports, binding.scope, &binding)?;
        let mut members = self.ruby_type_members(&types, &reference.name);
        members.retain(|&mut method| !is_class_method(&self.symbols[method as usize].signature));
        (!members.is_empty())
            .then(|| pick_members(self, members, Confidence::Inferred, reference.arity))
    }

    /// `row.keep` runs a method of the object where its class has one of the same name too, and
    /// `row.class.keep` or `kind.keep` behind `kind = Row` that of the class.
    pub(super) fn ruby_own_kind(&self, file: u32, reference: &Ref, members: &mut Ids) {
        let on_class = |symbol: u32| is_class_method(&self.symbols[symbol as usize].signature);
        let qualifier = reference.qualifier.as_deref().unwrap_or_default();
        let class = qualifier.ends_with(".class")
            || super::is_identifier(qualifier)
                && self
                    .binding(
                        file,
                        reference.scope,
                        qualifier,
                        reference.line,
                        reference.byte,
                    )
                    .and_then(|binding| binding.type_name.strip_prefix(facts::TYPEOF_PREFIX))
                    .is_some_and(|path| {
                        path.starts_with(|ch: char| ch.is_ascii_uppercase())
                            && !path.contains(['.', '('])
                    });
        if members.iter().any(|&member| on_class(member) == class) {
            members.retain(|&mut member| on_class(member) == class);
        }
    }

    /// The members of types, of a class that many files open once.
    pub(super) fn ruby_type_members(&self, types: &[u32], name: &str) -> Ids {
        let classes = self.ruby_classes();
        let (mut found, mut last) = (Ids::new(), None);
        let nearest = self.ruby_nearest(types, name);
        for class in nearest.as_deref().unwrap_or(types) {
            let first = classes.first.get(class);
            if first.is_none() || first != last {
                found.extend(self.ruby_members(*class, name));
                last = first;
            }
        }
        found
    }

    /// The members of types, else those of the object behind a class that hands every method on,
    /// and the types that have them.
    pub(super) fn ruby_handed(&self, types: &[u32], name: &str) -> (Ids, Ids) {
        let found = self.ruby_type_members(types, name);
        let below = self.ruby_below();
        if !found.is_empty() || below.forwards.is_empty() {
            return (found, Ids::from_slice(types));
        }
        let classes = self.ruby_classes();
        let mut open: Ids = types
            .iter()
            .filter_map(|class| classes.first.get(class).copied())
            .collect();
        open.dedup();
        let mut at = 0;
        while let Some(&class) = open.get(at)
            && open.len() <= SEVERAL
        {
            for &behind in below.forwards.get(&class).into_iter().flatten() {
                let found = self.ruby_members(behind, name);
                if !found.is_empty() {
                    return (found, smallvec::smallvec![behind]);
                }
            }
            for &above in below.above.get(&class).into_iter().flatten() {
                if !open.contains(&above) {
                    open.push(above);
                }
            }
            at += 1;
        }
        (Ids::new(), Ids::from_slice(types))
    }

    /// The objects around a name in a block, innermost first, and whether the block surely runs on
    /// each of them.
    fn ruby_objects(
        &self,
        file: u32,
        reference: &Ref,
        objects: &str,
        own: Ids,
    ) -> Vec<(Ids, bool)> {
        let mut current = own;
        let mut found: Vec<(Ids, bool)> = Vec::new();
        for object in objects.rsplit('<') {
            let (types, sure) = match object.strip_prefix('&') {
                Some(callee) => self.ruby_block_object(file, reference, callee, &current),
                None if object.is_empty() => (Ids::new(), false),
                None => {
                    let types = self.ruby_constant(file, reference.scope, object);
                    (types.unwrap_or_default(), true)
                }
            };
            if !types.is_empty() {
                current.clone_from(&types);
            }
            found.push((types, sure));
        }
        found.reverse();
        found
    }

    /// The object that the block of `row.each_cell do` runs on, `current` in front of it. Without
    /// the source of the method it is a guess: the object that takes the call.
    fn ruby_block_object(
        &self,
        file: u32,
        reference: &Ref,
        callee: &str,
        current: &Ids,
    ) -> (Ids, bool) {
        let (receiver, name) = match callee.rsplit_once('.') {
            Some((receiver, name)) => (Some(receiver), name),
            None => (None, callee),
        };
        let types = match receiver {
            None | Some("self") => current.clone(),
            Some(receiver) => self.ruby_receiver(file, reference, receiver),
        };
        let (methods, types) = self.ruby_handed(&types, name);
        let mut known = methods.iter().take(MOST_STEPS);
        if let Some(object) = known.find_map(|&method| self.ruby_runs_on(method, &types, 0)) {
            return (object, true);
        }
        // A method that is there and runs the block on nothing else calls it as it is.
        (
            if methods.is_empty() {
                types
            } else {
                Ids::new()
            },
            false,
        )
    }

    /// The type of a receiver written in front of the block around a reference.
    fn ruby_receiver(&self, file: u32, reference: &Ref, receiver: &str) -> Ids {
        if receiver.starts_with(|ch: char| ch.is_ascii_uppercase()) && !receiver.contains('.') {
            let types = self.ruby_constant(file, reference.scope, receiver);
            return types.unwrap_or_default();
        }
        let type_name = match receiver.ends_with("()") {
            true => receiver.to_owned(),
            false => format!("{}{receiver}", facts::TYPEOF_PREFIX),
        };
        let binding = Binding {
            scope: reference.scope,
            name: Name::default(),
            type_name: type_name.into(),
            line: reference.line,
            visibility: None,
            value_byte: reference.byte,
            declared: false,
        };
        self.file_imports
            .get(file as usize)
            .and_then(|imports| self.binding_type(file, imports, reference.scope, &binding))
            .map(|(types, _)| types)
            .unwrap_or_default()
    }

    /// What a method runs its block on when it is called on `types`: itself for
    /// `instance_eval(&block)`, a new object for `Scope.new(&block)` that does so.
    fn ruby_runs_on(&self, method: u32, types: &Ids, step: usize) -> Option<Ids> {
        if step > MOST_STEPS {
            return None;
        }
        let file = self.symbols[method as usize].file;
        let local = method - self.base[file as usize];
        let uses = self
            .binding(
                file,
                Some(local),
                facts::RUBY_BLOCK_USE,
                u32::MAX,
                facts::NO_BYTE,
            )
            .filter(|binding| binding.scope == Some(local))?;
        uses.type_name.split(' ').find_map(|callee| {
            let (receiver, name) = match callee.rsplit_once('.') {
                Some((receiver, name)) => (receiver, name),
                None => ("self", callee),
            };
            let own = matches!(receiver, "self" | "self.class");
            if own && facts::RUBY_RUNS.contains(&name) {
                return Some(types.clone());
            }
            let (types, taker) = match (own, name) {
                (true, "new") => (types.clone(), "initialize"),
                (true, _) => (types.clone(), name),
                (false, "new") => (
                    self.ruby_constant(file, Some(local), receiver)?,
                    "initialize",
                ),
                (false, _) => return None,
            };
            let takers = self.ruby_type_members(&types, taker);
            let mut takers = takers.iter().take(MOST_STEPS);
            takers.find_map(|&taker| self.ruby_runs_on(taker, &types, step + 1))
        })
    }

    /// A method that `RSpec.configure` gives every example.
    fn ruby_helped(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        if self.input.files[file as usize].role != Role::Test {
            return None;
        }
        let mut found = self.ruby_type_members(&self.ruby_below().helpers, &reference.name);
        found.retain(|&mut method| self.ruby_takes(method, reference.arity));
        (!found.is_empty()).then(|| pick(&found, Confidence::Inferred))
    }

    /// `YAML.load_row(1)` with `def YAML.load_row(a)` in any file: the constant names the owner.
    fn ruby_on_constant(&self, path: &str, reference: &Ref) -> Option<Outcome> {
        let named = self.by_name.get(reference.name.as_str())?;
        if named.len() > SEVERAL {
            return None;
        }
        let path = path.strip_prefix("::").unwrap_or(path);
        let found: Ids = named
            .iter()
            .copied()
            .filter(|&method| {
                let symbol = &self.symbols[method as usize];
                symbol.kind.is_callable()
                    && self.file_type(symbol.file) == Some(FileType::Ruby)
                    && constant_owner(&symbol.signature) == Some(path)
            })
            .collect();
        (!found.is_empty()).then(|| pick(&found, Confidence::Inferred))
    }

    /// The number of classes among parts of classes.
    pub(super) fn ruby_kinds(&self, types: &[u32]) -> usize {
        let classes = self.ruby_classes();
        let first = |class: &u32| classes.first.get(class).copied().unwrap_or(*class);
        let kinds: HashSet<u32> = types.iter().map(first).collect();
        kinds.len()
    }

    /// The classes that include one of these modules, if they are few.
    pub(super) fn ruby_including(&self, modules: &[u32]) -> Ids {
        let mut found = Ids::new();
        for &module in modules {
            if self.symbols[module as usize].kind != SymKind::Trait
                || self.file_type(self.symbols[module as usize].file) != Some(FileType::Ruby)
            {
                continue;
            }
            let first = self.ruby_classes().first.get(&module);
            let below = first.and_then(|first| self.ruby_below().classes.get(first));
            found.extend(below.into_iter().flatten().take(MAX_DISPATCH).copied());
        }
        found
    }

    fn ruby_below(&self) -> &RubyBelow {
        self.ruby_below.get_or_init(|| {
            let classes = self.ruby_classes();
            let mut below = RubyBelow::default();
            for parts in classes.parts.values() {
                let mut parents = Ids::new();
                for part in parts {
                    for parent in self.supertypes.get(part).into_iter().flatten() {
                        if let Some(&parent) = classes.first.get(parent)
                            && parent != parts[0]
                        {
                            parents.push(parent);
                        }
                    }
                }
                parents.sort_unstable();
                parents.dedup();
                for &parent in &parents {
                    below.classes.entry(parent).or_default().push(parts[0]);
                }
                below.above.insert(parts[0], parents);
            }
            for (&(class, name), own) in &classes.members {
                let named = self.by_name.get(name).map_or(0, |named| named.len());
                if named == own.len() || name == "initialize" {
                    continue;
                }
                let parents = below.above.get(&class).cloned().unwrap_or_default();
                for parent in parents {
                    for method in below.members(classes, parent, name) {
                        for &again in own {
                            let symbol = &self.symbols[again as usize];
                            let role = self.input.files[symbol.file as usize].role;
                            let methods = match role {
                                Role::Test => &mut below.tested,
                                _ => &mut below.methods,
                            };
                            if symbol.kind.is_callable() {
                                methods.entry(method).or_default().push(again);
                            }
                        }
                    }
                }
            }
            for &(file, scope, class) in &classes.forwards {
                let owner = classes.first.get(&(self.base[file as usize] + scope));
                let behind = self.ruby_constant(file, Some(scope), class);
                if let (Some(&owner), Some(behind)) = (owner, behind) {
                    below.forwards.entry(owner).or_default().push(behind[0]);
                }
            }
            for module in &classes.helpers {
                let parts = classes.parts.get(*module);
                below
                    .helpers
                    .extend(parts.and_then(|parts| parts.first()).copied());
            }
            let methods = below.methods.values_mut().chain(below.tested.values_mut());
            for found in below.classes.values_mut().chain(methods) {
                found.sort_unstable();
                found.dedup();
            }
            below
        })
    }

    /// A call on the own object: what a class below declares again may run instead.
    fn ruby_own(&self, file: u32, found: Ids, arity: u8) -> Outcome {
        let Outcome::Targets(mut targets, confidence) =
            pick_members(self, found, Confidence::Exact, arity)
        else {
            return Outcome::Ambiguous;
        };
        let below = self.ruby_below();
        // What only a test declares again does not run for the program.
        let in_test = self.input.files[file as usize].role == Role::Test;
        let again = [Some(&below.methods), in_test.then_some(&below.tested)];
        let (own, mut at, mut overridden) = (targets.len(), 0, false);
        while let Some(&(method, _)) = targets.get(at)
            && targets.len() <= MAX_DISPATCH
        {
            let again = again.iter().flatten();
            for &method in again.filter_map(|again| again.get(&method)).flatten() {
                overridden = true;
                if !targets.iter().any(|&(known, _)| known == method) {
                    targets.push((method, Confidence::Inferred));
                }
                if targets.len() > MAX_DISPATCH {
                    break;
                }
            }
            at += 1;
        }
        if targets.len() > MAX_DISPATCH {
            targets.truncate(own);
        }
        if !overridden {
            return Outcome::Targets(targets, confidence);
        }
        for target in &mut targets {
            target.1 = Confidence::Inferred;
        }
        Outcome::Targets(targets, Confidence::Inferred)
    }

    /// The methods without a class that a name at `byte` can reach: those of the innermost block
    /// around both, never through a class that a block makes at `made`.
    fn ruby_visible(&self, file: u32, name: &str, made: u32, byte: u32) -> Ids {
        let (mut found, mut nearest) = (Ids::new(), 0);
        let Some(facts) = self.facts(file) else {
            return found;
        };
        for local in self.ruby_alone(file, facts, name) {
            let start = match self.ruby_def(file, local) {
                None => 0,
                Some((block, _))
                    if byte == facts::NO_BYTE
                        || block.contains(&byte) && block.start + 1 >= made =>
                {
                    block.start + 1
                }
                Some(_) => continue,
            };
            if start > nearest {
                found.clear();
                nearest = start;
            }
            if start == nearest {
                found.push(self.base[file as usize] + local);
            }
        }
        found
    }

    /// The methods of a file without a class and without a constant in front of their name; none
    /// if they are too many to tell apart.
    fn ruby_alone(&self, file: u32, facts: &facts::Facts, name: &str) -> Ids {
        let found: Ids = self
            .named_symbols(file, facts, name)
            .filter(|(_, symbol)| {
                *symbol.name == *name
                    && symbol.parent.is_none()
                    && symbol.kind().is_callable()
                    && constant_owner(&symbol.signature).is_none()
            })
            .map(|(local, _)| local as u32)
            .take(MOST_ALONE + 1)
            .collect();
        if found.len() > MOST_ALONE {
            return Ids::new();
        }
        found
    }

    /// The methods `name` in the block of a method that stands in no class: both belong to the
    /// class without a name that the block makes.
    fn ruby_beside(&self, method: u32, name: &str) -> Ids {
        let symbol = &self.symbols[method as usize];
        let file = symbol.file;
        let own = method - self.base[file as usize];
        let block = |local: u32| self.ruby_def(file, local).map(|(block, _)| block);
        let (Some(facts), Some(around), true) =
            (self.facts(file), block(own), symbol.kind.is_callable())
        else {
            return Ids::new();
        };
        let mut found = self.ruby_alone(file, facts, name);
        found.retain(|local| block(*local).as_ref() == Some(&around));
        found
            .iter()
            .map(|local| self.base[file as usize] + local)
            .collect()
    }

    /// The types that a call of `name` reaches: the own methods of a class without a name come
    /// before those of what it includes.
    pub(super) fn ruby_nearest(&self, types: &[u32], name: &str) -> Option<Ids> {
        let &first = types.first().filter(|_| types.len() > 1)?;
        let own = &self.symbols[first as usize];
        (own.kind.is_callable()
            && self.file_type(own.file) == Some(FileType::Ruby)
            && !self.ruby_beside(first, name).is_empty())
        .then(|| smallvec::smallvec![first])
    }

    /// The one method of this name in a file that stands in no class.
    pub(super) fn ruby_only(&self, file: u32, name: &str) -> Ids {
        let found = match self.facts(file) {
            Some(facts) => self.ruby_alone(file, facts, name),
            None => return Ids::new(),
        };
        let first = self.base[file as usize];
        match found.as_slice() {
            &[local] => smallvec::smallvec![first + local],
            _ => Ids::new(),
        }
    }

    /// The block that a method without a class stands in, and the bytes around that block where
    /// blocks beside it can call it.
    fn ruby_def(
        &self,
        file: u32,
        local: u32,
    ) -> Option<(std::ops::Range<u32>, Option<std::ops::Range<u32>>)> {
        let binding = self
            .binding(file, Some(local), "def", u32::MAX, facts::NO_BYTE)
            .filter(|binding| binding.scope == Some(local))?;
        let beside = binding
            .type_name
            .split_once(':')
            .and_then(|(start, end)| Some(start.parse::<u32>().ok()?..end.parse::<u32>().ok()?));
        Some((binding.visibility.clone()?, beside))
    }

    /// `save(row)`, `self.save(row)` and `row` as a value: a method of the class around it, else of
    /// the file. In a block that runs on another object also one of that object.
    pub(super) fn ruby_bare_call(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        if !matches!(reference.kind, RefKind::Call | RefKind::Value)
            || reference
                .name
                .starts_with(|ch: char| ch.is_ascii_uppercase())
        {
            return None;
        }
        // The framework runs the block of `get "/rows" do .. end` on an object of the class.
        let operation = reference.scope.is_some_and(|scope| {
            self.symbols[(self.base[file as usize] + scope) as usize].kind == SymKind::Op
        });
        let block = match reference.qualifier.as_deref() {
            None | Some("self") => None,
            Some(qualifier) if operation && qualifier.starts_with("do:0:") => None,
            Some(qualifier) => Some(facts::ruby_block(qualifier)?),
        };
        let made = block.map_or(0, |(made, _)| made);
        let name = reference.name.as_str();
        // A method that the new class of the block declares itself.
        let inner = match made {
            0 => Ids::new(),
            _ => self.ruby_visible(file, name, made, reference.byte),
        };
        if !inner.is_empty() {
            return Some(pick_members(
                self,
                inner,
                Confidence::Inferred,
                reference.arity,
            ));
        }
        let around = match made {
            0 => self.owner_type(file, reference.scope).unwrap_or_default(),
            _ => Ids::new(),
        };
        let objects = match block {
            Some((_, objects)) if self.by_name.contains_key(name) => {
                self.ruby_objects(file, reference, objects, around.clone())
            }
            _ => Vec::new(),
        };
        let first = |sure: bool| {
            let objects = objects.iter().filter(|object| object.1 == sure);
            objects
                .map(|(types, _)| {
                    let (mut found, _) = self.ruby_handed(types, name);
                    found.retain(|&mut method| self.ruby_takes(method, reference.arity));
                    found
                })
                .find(|found| !found.is_empty())
                .map(|found| pick_members(self, found, Confidence::Inferred, reference.arity))
        };
        if let Some(stated) = first(true) {
            return Some(stated);
        }
        if made == 0 {
            let mut found: Ids = around
                .iter()
                .flat_map(|&class| self.members(class, name))
                .collect();
            if found.len() > SEVERAL {
                return Some(Outcome::Ambiguous);
            }
            // `def self.open` beside `def open`: a method calls its own kind.
            if let Some(scope) = reference.scope {
                let on_class =
                    |symbol: u32| is_class_method(&self.symbols[symbol as usize].signature);
                // The body of a class runs on the class.
                let scope = self.base[file as usize] + scope;
                let caller = self.symbols[scope as usize].kind.is_type() || on_class(scope);
                if found.iter().any(|&method| on_class(method) == caller) {
                    found.retain(|&mut method| on_class(method) == caller);
                }
            }
            if !found.is_empty() {
                let own = self.ruby_own(file, found, reference.arity);
                // The block can run on another object, `Api.define do load end`.
                return Some(match (own, block) {
                    (Outcome::Targets(mut targets, _), Some(_)) => {
                        targets
                            .iter_mut()
                            .for_each(|target| target.1 = Confidence::Inferred);
                        Outcome::Targets(targets, Confidence::Inferred)
                    }
                    (own, _) => own,
                });
            }
            let found = self.ruby_visible(file, name, made, reference.byte);
            if !found.is_empty() {
                let confidence = match block {
                    Some(_) => Confidence::Inferred,
                    None => Confidence::Exact,
                };
                return Some(pick_members(self, found, confidence, reference.arity));
            }
            if reference.qualifier.is_some()
                && let Some(mixed) = self.ruby_mixed(file, reference)
            {
                return Some(mixed);
            }
        }
        let innermost = block?.1.split('<').next().unwrap_or_default();
        if !innermost.is_empty()
            && !innermost.starts_with('&')
            && self
                .ruby_constant(file, reference.scope, innermost)
                .is_none()
        {
            return Some(Outcome::External);
        }
        let guess = first(false).or_else(|| self.ruby_helped(file, reference));
        Some(guess.unwrap_or_else(|| self.ruby_named(file, reference)))
    }

    /// The only method of that name which takes the arguments, for a block on an unknown object:
    /// one of the blocks beside it, else one that Ruby loads for the file.
    fn ruby_named(&self, file: u32, reference: &Ref) -> Outcome {
        let name = reference.name.as_str();
        let Some(facts) = self.facts(file) else {
            return Outcome::Unresolved;
        };
        if CORE.contains(&name) || is_sign(name) || super::is_common_member(name) {
            return Outcome::Unresolved;
        }
        // Helpers of the file in some block: of a block beside it, else of any, before those of
        // another file.
        let (mut beside, mut near) = (Ids::new(), Ids::new());
        for local in self.ruby_alone(file, facts, name) {
            let method = self.base[file as usize] + local;
            if self.ruby_takes(method, reference.arity)
                && let Some((_, Some(around))) = self.ruby_def(file, local)
            {
                near.push(method);
                if around.contains(&reference.byte) {
                    beside.push(method);
                }
            }
        }
        if !beside.is_empty() {
            return pick(&beside, Confidence::Inferred);
        }
        let named = self
            .by_name
            .get(name)
            .map_or(&[][..], |named| named.as_slice());
        if named.len() > SEVERAL || self.ruby_classes().others.contains(name) {
            return Outcome::Unresolved;
        }
        if !near.is_empty() {
            return pick(&near, Confidence::Inferred);
        }
        let found: Ids = named
            .iter()
            .copied()
            .filter(|&method| {
                let symbol = &self.symbols[method as usize];
                symbol.kind.is_callable()
                    && self.file_type(symbol.file) == Some(FileType::Ruby)
                    && (symbol.parent != NONE
                        || symbol.file != file && constant_owner(&symbol.signature).is_none())
                    && self.ruby_loads(file, symbol.file)
                    && self.ruby_takes(method, reference.arity)
            })
            .collect();
        pick(&found, Confidence::Inferred)
    }

    /// Whether Ruby can have both files loaded: a script in `benchmark/` is loaded by nothing in
    /// `spec/`, a test file by no other file, unless the file requires it.
    pub(super) fn ruby_loads(&self, file: u32, other: u32) -> bool {
        let (own, target) = (
            &self.input.files[file as usize],
            &self.input.files[other as usize],
        );
        let required = || {
            self.file_imports
                .get(file as usize)
                .is_some_and(|imports| imports.files.iter().any(|&(_, known)| known == other))
        };
        let folder = top_folder(&target.path);
        if SCRIPTS.contains(&folder) {
            return folder == top_folder(&own.path) || required();
        }
        let folders = || target.path.split('/').rev().skip(1);
        // Whatever its name: `lib/shop/order_spec.rb`.
        let library = folders().any(|folder| matches!(folder, "lib" | "app"))
            && !folders().any(|folder| matches!(folder, "spec" | "test"));
        library
            || target.role != Role::Test
            || file == other
            || own.role == Role::Test && !is_test_file(&target.path)
            || required()
    }

    /// A module, or a class with classes below it, calls what these have: `ready?` in `module Dsl`
    /// that `class Api` includes, also from another module that it includes.
    pub(super) fn ruby_mixed(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let name = reference.name.as_str();
        self.by_name.get(name)?;
        let classes = self.ruby_classes();
        let below = self.ruby_below();
        let mut open: Ids = self
            .owner_type(file, reference.scope)?
            .iter()
            .filter_map(|class| classes.first.get(class).copied())
            .collect();
        let in_test = self.input.files[file as usize].role == Role::Test;
        let (mut found, mut at) = (Ids::new(), 0);
        while let Some(class) = open.get(at) {
            let children = below
                .classes
                .get(class)
                .map_or(&[][..], |found| found.as_slice());
            if open.len() + children.len() > SEVERAL {
                return None;
            }
            for &class in children {
                if !open.contains(&class) {
                    open.push(class);
                    found.extend(below.members(classes, class, name));
                }
            }
            at += 1;
        }
        found.retain(|&mut method| {
            let symbol = &self.symbols[method as usize];
            symbol.kind.is_callable()
                && (in_test || self.input.files[symbol.file as usize].role != Role::Test)
                && self.ruby_takes(method, reference.arity)
        });
        found.sort_unstable();
        found.dedup();
        (!found.is_empty() && found.len() <= MAX_DISPATCH).then(|| {
            let targets = found
                .iter()
                .map(|&method| (method, Confidence::Inferred))
                .collect();
            Outcome::Targets(targets, Confidence::Inferred)
        })
    }

    /// A bare call that neither the class nor the file answers: a method of a class below, never
    /// one of another test file.
    pub(super) fn ruby_guess(&self, file: u32, reference: &Ref, outcome: Outcome) -> Outcome {
        let mut targets = match outcome {
            Outcome::External => return outcome,
            Outcome::Targets(targets, _) => targets,
            Outcome::Ambiguous | Outcome::Unresolved => {
                return self
                    .ruby_mixed(file, reference)
                    .or_else(|| self.ruby_helped(file, reference))
                    .unwrap_or(outcome);
            }
        };
        targets.retain(|&mut (symbol, _)| {
            self.symbols.get(symbol as usize).is_none_or(|symbol| {
                let other = &self.input.files[symbol.file as usize];
                // `def YAML.load_row` needs its constant.
                let bare = symbol.parent != NONE || constant_owner(&symbol.signature).is_none();
                bare && (symbol.file == file
                    || other.role != Role::Test
                    || !symbol.kind.is_callable()
                    || symbol.parent == NONE && !is_test_file(&other.path))
            })
        });
        for target in &mut targets {
            target.1 = Confidence::Inferred;
        }
        if targets.is_empty() {
            self.ruby_mixed(file, reference)
                .or_else(|| self.ruby_helped(file, reference))
                .unwrap_or(Outcome::Unresolved)
        } else {
            Outcome::Targets(targets, Confidence::Inferred)
        }
    }

    /// The parameter of the block of `request do |response|`: what the method yields.
    pub(super) fn ruby_yielded(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        call: &str,
    ) -> Option<Ids> {
        let callee = super::receiver_call(call, scope, binding.line, binding.value_byte);
        let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &callee) else {
            return None;
        };
        let &[(method, _)] = targets.as_slice() else {
            return None;
        };
        let owner = self.symbols[method as usize].file;
        let inside = method - self.base[owner as usize];
        let handed = self
            .facts(owner)?
            .bindings
            .iter()
            .find(|known| known.scope == Some(inside) && known.name == "yield")?;
        self.ruby_result(owner, Some(inside), &handed.type_name)
            .map(|(types, _)| types)
    }

    /// The methods that take this many arguments; all when none does.
    pub(super) fn ruby_taking(&self, candidates: &[u32], arity: u8) -> Ids {
        let taking: Ids = candidates
            .iter()
            .copied()
            .filter(|&symbol| self.ruby_takes(symbol, arity))
            .collect();
        if taking.is_empty() {
            Ids::from_slice(candidates)
        } else {
            taking
        }
    }

    pub(super) fn ruby_takes(&self, method: u32, arity: u8) -> bool {
        parameters(&self.symbols[method as usize].signature).is_none_or(|(required, total)| {
            arity == facts::NO_ARITY || (required..=total).contains(&usize::from(arity))
        })
    }
}

/// The least and the greatest number of arguments: keywords count as one hash, a block not at all.
fn parameters(signature: &str) -> Option<(usize, usize)> {
    if signature.contains('…') {
        return None;
    }
    if !signature.starts_with("def ") {
        return made_parameters(signature).map(listed_parameters);
    }
    let Some(open) = signature.find('(') else {
        return Some((0, 0));
    };
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    Some(listed_parameters(&signature[open + 1..close]))
}

/// The parameters of `define_method(name) do |path, &block|`, none without `|`.
fn made_parameters(signature: &str) -> Option<&str> {
    let made = &signature[signature.find("define_")?..];
    if ["->", "lambda", "proc", "Proc"]
        .iter()
        .any(|value| made.contains(value))
    {
        return None;
    }
    let block = [" do", " {"]
        .iter()
        .filter_map(|open| Some(made.find(open)? + open.len()))
        .min()?;
    match made[block..].trim_start().strip_prefix('|') {
        Some(list) => list.split_once('|').map(|(list, _)| list),
        None => Some(""),
    }
}

fn listed_parameters(list: &str) -> (usize, usize) {
    let (mut required, mut total, mut keywords) = (0, 0, false);
    let (mut depth, mut start) = (0_usize, 0);
    for (at, byte) in list.bytes().chain(*b",").enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 || at == list.len() => {
                let item = list[start..at].trim();
                start = at + 1;
                if item.is_empty() || item.starts_with('&') {
                    continue;
                }
                let name = item.trim_end_matches(|ch: char| ch != ':' && ch != ' ');
                if item.starts_with("**")
                    || name.trim_end().ends_with(':') && !item.contains(" = ")
                    || item.ends_with(':')
                {
                    keywords = true;
                } else if item.starts_with('*') || item == "..." {
                    total = usize::from(facts::NO_ARITY);
                } else {
                    total += 1;
                    required += usize::from(!item.contains('='));
                }
            }
            _ => {}
        }
    }
    (required, total + usize::from(keywords))
}

#[cfg(test)]
mod tests {
    use super::parameters;

    #[test]
    fn a_head_tells_how_many_arguments_it_takes() {
        for (signature, expected) in [
            ("def save", Some((0, 0))),
            ("def save(a, b = {}, &block)", Some((1, 2))),
            ("def self.save(a, key: 1, other:)", Some((1, 2))),
            ("def save(a, **options)", Some((1, 2))),
            ("def save(a, *rest)", Some((1, 255))),
            ("def save(a = [1, 2], b)", Some((1, 2))),
            ("def save(a, …", None),
            ("define_method(name) { |a, b = 1| a }", Some((1, 2))),
            ("define_method :\"#{name}=\" do |a|", Some((1, 1))),
            (
                "%i[a b].each { |name| define_method(name) { 1 } }",
                Some((0, 0)),
            ),
            ("define_method(name, &block)", None),
            ("define_method :a, ->(b) { b }", None),
        ] {
            assert_eq!(parameters(signature), expected, "{signature}");
        }
    }
}
