//! What a PowerShell command, member or type names. A function is looked up the way a session finds
//! it: the blocks and functions around, dot-sourced files, imported modules with what they export,
//! the module that loads this file. What only a build puts together, or a name that is unique in
//! the tree, is inferred (`src/extract/powershell.rs` reads the declarations). Names ignore case.

use std::borrow::Cow;

use super::*;
use crate::extract::powershell::{parts, plain, words};

/// Nested expressions, dot-sourced files and base classes; longer chains are a cycle.
const DEPTH: usize = 40;
/// More declarations than an answer names.
const SEVERAL: usize = 4;
/// More paths than a loader names.
const PATHS: usize = 4000;

#[derive(Default)]
pub(super) struct PowerShell<'a> {
    files: HashMap<u32, Script<'a>>,
    /// Files per lower-case path.
    paths: HashMap<String, u32>,
    /// Functions of files outside of others, per name.
    functions: HashMap<&'a str, Vec<Function>>,
    /// Names that some function has, wherever it stands.
    declared: HashSet<&'a str>,
    classes: Vec<Class<'a>>,
    named: HashMap<&'a str, Vec<usize>>,
    /// Folders of manifests.
    packages: HashSet<String>,
    /// Files that load a file into their session.
    sessions: HashMap<u32, Vec<u32>>,
    /// Per file that loads others: itself and all of them, and the names they give. The one that is
    /// loaded last stays.
    closures: HashMap<u32, Vec<u32>>,
    given: HashMap<u32, HashMap<&'a str, Named<'a>>>,
    /// Module files per name.
    modules: HashMap<String, Vec<(String, u32)>>,
    aliases: HashMap<&'a str, Vec<(u32, &'a str)>>,
}

#[derive(Clone)]
enum Named<'a> {
    Functions(Vec<(u32, bool)>),
    Alias(&'a str),
}

#[derive(Clone, Copy, PartialEq)]
struct Function {
    file: u32,
    symbol: u32,
}

#[derive(Default)]
struct Script<'a> {
    /// In lower case.
    path: String,
    scopes: Vec<Scope<'a>>,
    imports: Vec<Import<'a>>,
    /// Names a module lists for others; `?` if it computes them.
    exports: Vec<&'a str>,
    /// Parts of a manifest.
    loads: Vec<u32>,
    /// Modules of `using module`: they bring their classes along.
    used: Vec<u32>,
}

#[derive(Default)]
struct Scope<'a> {
    parent: u32,
    kind: &'a str,
    /// The class around a method, the module that `InModuleScope` opens.
    given: &'a str,
    /// Symbols, and whether each is declared under a condition.
    functions: HashMap<&'a str, Vec<(u32, bool)>>,
    aliases: HashMap<&'a str, &'a str>,
    values: HashMap<&'a str, Vec<(&'a str, &'a str)>>,
    sourced: Vec<u32>,
    brought: Vec<Brought<'a>>,
    /// The module that `InModuleScope` opens.
    module: Option<u32>,
}

/// `Import-Module Shop -Prefix My -Function Get-Order`
#[derive(Clone, Copy)]
struct Brought<'a> {
    file: u32,
    prefix: &'a str,
    /// Names behind `;`, empty for all.
    listed: &'a str,
}

struct Import<'a> {
    scope: u32,
    /// Where its words are read: `$_` is known in the block of a pipeline only.
    inside: u32,
    form: &'a str,
    line: u32,
    text: &'a str,
    prefix: &'a str,
    listed: &'a str,
}

struct Class<'a> {
    file: u32,
    symbol: Option<u32>,
    kind: &'a str,
    bases: Vec<&'a str>,
    methods: Vec<Method<'a>>,
    fields: Vec<Field<'a>>,
}

struct Method<'a> {
    name: &'a str,
    symbol: Option<u32>,
    parameters: Vec<&'a str>,
    result: &'a str,
    constructor: bool,
}

struct Field<'a> {
    name: &'a str,
    symbol: Option<u32>,
    written: &'a str,
}

/// Where a name stands.
type At = (u32, u32);

/// Types of variables that one question has found, per scope and name.
#[derive(Default)]
struct Seen {
    known: HashMap<(u32, String), Option<String>>,
    depth: usize,
}

/// Members of lists and tables, not of what they hold.
const OF_LISTS: [&str; 42] = [
    "add",
    "addrange",
    "binarysearch",
    "capacity",
    "clear",
    "clone",
    "contains",
    "containskey",
    "copyto",
    "count",
    "dequeue",
    "enqueue",
    "exists",
    "find",
    "findall",
    "foreach",
    "getenumerator",
    "getlength",
    "gettype",
    "getvalue",
    "indexof",
    "insert",
    "isfixedsize",
    "isreadonly",
    "item",
    "keys",
    "length",
    "longlength",
    "peek",
    "pop",
    "push",
    "rank",
    "remove",
    "removeall",
    "removeat",
    "reverse",
    "setvalue",
    "sort",
    "syncroot",
    "toarray",
    "tostring",
    "values",
];

/// How a name reaches its declaration: seen in the sources, or put together by a build or guessed
/// from the only declaration of the name.
type Proof = Confidence;

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// A path with `.` and `..` taken out; one that leaves the tree has none.
fn normal(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// `*` and `?` as PowerShell reads them.
fn fits(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.as_bytes(), text.as_bytes());
    let (mut p, mut t, mut star) = (0, 0, None);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) && pattern[p] != b'*'
        {
            p += 1;
            t += 1;
        } else if pattern.get(p) == Some(&b'*') {
            star = Some((p, t));
            p += 1;
        } else if let Some((at, from)) = star {
            p = at + 1;
            t = from + 1;
            star = Some((at, from + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

/// The type that a collection holds.
fn element(written: &str) -> &str {
    if let Some(one) = written.strip_suffix("[]") {
        return one;
    }
    let name = written.strip_prefix("system.").unwrap_or(written);
    let name = name.strip_prefix("collections.generic.").unwrap_or(name);
    for kind in [
        "list[",
        "ilist[",
        "hashset[",
        "queue[",
        "stack[",
        "ienumerable[",
    ] {
        if let Some(inside) = name
            .strip_prefix(kind)
            .and_then(|name| name.strip_suffix(']'))
        {
            return inside;
        }
    }
    written
}

impl<'a> Index<'a> {
    fn powershell(&self) -> &PowerShell<'a> {
        self.powershell.get_or_init(|| {
            let mut shell = PowerShell::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) == Some(FileType::PowerShell) {
                    let path = self.input.files[file as usize].path.to_lowercase();
                    self.read_script(file, &path, &mut shell);
                    let name = path.rsplit('/').next().unwrap_or(&path);
                    let module = name.strip_suffix(".psd1").or(name.strip_suffix(".psm1"));
                    if let Some(module) = module {
                        shell
                            .modules
                            .entry(module.to_owned())
                            .or_default()
                            .push((path.clone(), file));
                    }
                    shell.paths.insert(path, file);
                }
            }
            self.load_scripts(&mut shell);
            shell
        })
    }

    fn read_script(&self, file: u32, path: &str, shell: &mut PowerShell<'a>) {
        let mut script = Script {
            path: path.to_owned(),
            scopes: vec![Scope {
                kind: "file",
                ..Scope::default()
            }],
            ..Script::default()
        };
        let lines = self
            .facts(file)
            .and_then(|facts| facts.source_identity(SourceIdentityKind::PowerShellDeclarations, 0))
            .unwrap_or_default();
        let mut of: HashMap<&str, usize> = HashMap::default();
        for line in lines.lines() {
            let mut fields = line.split('\t');
            let mark = fields.next().unwrap_or_default();
            let [first, second, third, fourth, fifth, sixth] =
                std::array::from_fn(|_| fields.next().unwrap_or_default());
            let scope: usize = first.parse().unwrap_or_default();
            match mark {
                "S" => script.scopes.push(Scope {
                    parent: second.parse().unwrap_or_default(),
                    kind: third,
                    given: fourth,
                    ..Scope::default()
                }),
                "F" => {
                    shell.declared.insert(second);
                    if let (Some(symbol), Some(holder)) = (
                        self.script_symbol(file, third, second),
                        script.scopes.get_mut(scope),
                    ) {
                        holder
                            .functions
                            .entry(second)
                            .or_default()
                            .push((symbol, fourth == "?"));
                        if scope == 0 {
                            shell
                                .functions
                                .entry(second)
                                .or_default()
                                .push(Function { file, symbol });
                        }
                    }
                }
                "L" => {
                    if let Some(holder) = script.scopes.get_mut(scope) {
                        holder.aliases.insert(second, third);
                    }
                    if scope == 0 {
                        shell.aliases.entry(second).or_default().push((file, third));
                    }
                }
                "V" => {
                    if let Some(holder) = script.scopes.get_mut(scope) {
                        holder
                            .values
                            .entry(second)
                            .or_default()
                            .push((third, fourth));
                    }
                }
                "I" => script.imports.push(Import {
                    scope: first
                        .split('/')
                        .next()
                        .and_then(|scope| scope.parse().ok())
                        .unwrap_or_default(),
                    inside: first
                        .rsplit('/')
                        .next()
                        .and_then(|scope| scope.parse().ok())
                        .unwrap_or_default(),
                    form: second,
                    line: third.parse().unwrap_or_default(),
                    text: fourth,
                    prefix: fifth,
                    listed: sixth,
                }),
                "X" => script.exports.push(first),
                "K" => {
                    shell.packages.insert(folder(path).to_owned());
                }
                "C" => {
                    of.insert(first, shell.classes.len());
                    shell
                        .named
                        .entry(first)
                        .or_default()
                        .push(shell.classes.len());
                    shell.classes.push(Class {
                        file,
                        symbol: self.script_symbol(file, second, first),
                        kind: third,
                        bases: fourth.split(';').filter(|base| !base.is_empty()).collect(),
                        methods: Vec::new(),
                        fields: Vec::new(),
                    });
                }
                "M" | "P" => {
                    let Some(class) = of.get(first).and_then(|&at| shell.classes.get_mut(at))
                    else {
                        continue;
                    };
                    let symbol = self.script_symbol(file, third, second);
                    if mark == "P" {
                        class.fields.push(Field {
                            name: second,
                            symbol,
                            written: fourth,
                        });
                    } else {
                        class.methods.push(Method {
                            name: second,
                            symbol,
                            parameters: fourth.split_terminator(';').collect(),
                            constructor: fifth == "new",
                            result: sixth,
                        });
                    }
                }
                _ => {}
            }
        }
        shell.files.insert(file, script);
    }

    fn script_symbol(&self, file: u32, line: &str, name: &str) -> Option<u32> {
        let line: u32 = line.parse().ok()?;
        let symbols = &self.facts(file)?.symbols;
        let from = symbols.partition_point(|symbol| symbol.line < line);
        symbols[from..]
            .iter()
            .take_while(|symbol| symbol.line == line)
            .position(|symbol| symbol.name.to_lowercase() == name)
            .map(|at| self.base[file as usize] + (from + at) as u32)
    }

    /// Follows the paths of dot-sourced files, modules and manifests.
    fn load_scripts(&self, shell: &mut PowerShell<'a>) {
        let mut files: Vec<u32> = shell.files.keys().copied().collect();
        files.sort_unstable();
        for &file in &files {
            let mut found = Vec::new();
            for import in &shell.files[&file].imports {
                let targets = self.script_targets(shell, file, import);
                let brought = |file: u32| Brought {
                    file,
                    prefix: import.prefix,
                    listed: import.listed,
                };
                let targets: Vec<Brought> = targets
                    .into_iter()
                    .filter(|&target| target != file)
                    .map(brought)
                    .collect();
                found.push((import.scope as usize, import.form, targets));
            }
            let own = &shell.files[&file];
            let opened: Vec<(usize, u32)> = own
                .scopes
                .iter()
                .enumerate()
                .filter(|(_, scope)| scope.kind == "block" && !scope.given.is_empty())
                .filter_map(|(at, scope)| {
                    let name = words(scope.given).pop()?.to_lowercase();
                    Some((at, shell.module(&own.path, &name)?))
                })
                .collect();
            let Some(script) = shell.files.get_mut(&file) else {
                continue;
            };
            for (at, module) in opened {
                script.scopes[at].module = Some(module);
            }
            for (scope, form, targets) in found {
                let files = targets.iter().map(|target| target.file);
                if form == "using" {
                    script.used.extend(files.clone());
                }
                match (form, script.scopes.get_mut(scope)) {
                    ("part", _) => script.loads.extend(files),
                    ("dot", Some(scope)) => scope.sourced.extend(files),
                    ("import" | "using", Some(scope)) => scope.brought.extend(targets),
                    _ => {}
                }
            }
        }
        for &file in &files {
            let own = &shell.files[&file];
            if own.scopes[0].sourced.is_empty() && own.loads.is_empty() {
                continue;
            }
            let closure = shell.collect_closure(file);
            let mut given: HashMap<&'a str, Named<'a>> = HashMap::default();
            // The own functions, then the files from the last one on.
            for part in closure.iter().take(1).chain(closure.iter().skip(1).rev()) {
                let Some(top) = shell.files.get(part).map(|script| &script.scopes[0]) else {
                    continue;
                };
                for (&name, functions) in &top.functions {
                    given
                        .entry(name)
                        .or_insert_with(|| Named::Functions(functions.clone()));
                }
                for (&name, &meant) in &top.aliases {
                    given.entry(name).or_insert(Named::Alias(meant));
                }
            }
            for &member in &closure[1..] {
                shell.sessions.entry(member).or_default().push(file);
            }
            shell.given.insert(file, given);
            shell.closures.insert(file, closure);
        }
    }

    fn script_targets(&self, shell: &PowerShell<'a>, file: u32, import: &Import<'a>) -> Vec<u32> {
        let own = self.input.files[file as usize].path.to_lowercase();
        let paths = shell.path_texts(&own, (file, import.inside), import.text, &mut Vec::new());
        let mut found = Vec::new();
        for path in paths {
            let path = path.to_lowercase();
            let target = match import.form {
                "import" | "using" | "scope" => shell.module(&own, &path),
                "part" => shell
                    .file(&own, &path)
                    .or_else(|| shell.file(&own, &format!("{path}.psm1"))),
                _ => shell.file(&own, &path),
            };
            found.extend(target.filter(|target| !found.contains(target)));
        }
        found
    }

    /// The files that a script loads or runs.
    pub(super) fn powershell_imports(&self, file: u32, imports: &mut Imports) {
        let shell = self.powershell();
        let Some(script) = shell.files.get(&file) else {
            return;
        };
        for import in &script.imports {
            let targets = self.script_targets(shell, file, import);
            imports.line = import.line;
            if targets.is_empty()
                && matches!(import.form, "import" | "using")
                && let [name] = words(import.text).as_slice()
                && !name.contains(['/', '\\', '.'])
            {
                imports.externals.push(name.clone());
            }
            for target in targets {
                if target != file {
                    imports.file(target);
                }
            }
        }
    }

    pub(super) fn powershell_use(&self, file: u32, line: &str) -> Outcome {
        self.powershell_target(file, line)
            .unwrap_or(Outcome::External)
    }

    fn powershell_target(&self, file: u32, line: &str) -> Option<Outcome> {
        let mut fields = line.split('\t');
        let scope: u32 = fields.next()?.parse().ok()?;
        let (mode, callee) = (fields.next()?, fields.next()?);
        let shell = self.powershell();
        let at = (file, scope);
        let one = |(proof, symbols): (Proof, Vec<u32>)| -> Option<Outcome> {
            if symbols.is_empty() || symbols.len() > SEVERAL {
                return None;
            }
            Some(Outcome::Targets(
                symbols.iter().map(|&symbol| (symbol, proof)).collect(),
                proof,
            ))
        };
        match mode {
            "c" => one(shell.function(&plain(callee.strip_prefix('\'')?), at, 0)?),
            "e" => one(shell.listed(file, &plain(callee.strip_prefix('\'')?))?),
            "t" => {
                let (proof, class) = shell.class(callee, file)?;
                one((proof, vec![shell.classes[class].symbol?]))
            }
            "v" => one(shell.variable(self, callee, file)?),
            "n" => {
                let (proof, class) = shell.class(callee, file)?;
                let arguments = shell.arguments(at, fields);
                let constructors: Vec<&Method> = shell.classes[class]
                    .methods
                    .iter()
                    .filter(|method| method.constructor)
                    .collect();
                if constructors.is_empty() {
                    return one((proof, vec![shell.classes[class].symbol?]));
                }
                shell.chosen(file, &constructors, &arguments, proof)
            }
            // `BigCart() : base()`
            "f" => {
                let class = shell.around(at)?;
                let class = if callee == "base" {
                    shell.lineage(class).get(1).copied()?
                } else {
                    class
                };
                let arguments = shell.arguments(at, fields);
                let constructors: Vec<&Method> = shell.classes[class]
                    .methods
                    .iter()
                    .filter(|method| method.constructor)
                    .collect();
                if constructors.is_empty() {
                    return Some(exact(shell.classes[class].symbol?));
                }
                shell.chosen(file, &constructors, &arguments, Confidence::Exact)
            }
            "m" | "p" => {
                let pieces = parts(callee.strip_prefix('(')?.strip_suffix(')')?);
                let [sign, owner, name] = pieces.as_slice() else {
                    return None;
                };
                let owner = shell.owner(at, sign, owner, &mut Seen::default())?;
                // `$rows.Count` belongs to the list, `$rows.Name` to each of its rows.
                let row = element(&owner);
                if row != owner && OF_LISTS.contains(name) {
                    return None;
                }
                let (proof, class) = shell.class(row, file)?;
                if mode == "p" {
                    let field = shell.field(class, name)?;
                    return one((proof, vec![field.symbol?]));
                }
                let arguments = shell.arguments(at, fields);
                shell.chosen(file, &shell.methods(class, name), &arguments, proof)
            }
            _ => None,
        }
    }
}

impl<'a> PowerShell<'a> {
    // Files

    /// A file by its path from the folder of another file or from the root.
    fn file(&self, own: &str, path: &str) -> Option<u32> {
        let path = path.replace('\\', "/");
        let from_root = || self.paths.get(&normal(&path)?).copied();
        if path.starts_with('/') {
            return from_root();
        }
        let near = normal(&format!("{}/{path}", folder(own)))
            .and_then(|path| self.paths.get(&path).copied());
        near.or_else(from_root)
    }

    /// The manifest or module file of a name or path.
    fn module(&self, own: &str, path: &str) -> Option<u32> {
        let path = path.replace('\\', "/");
        let path = path.trim_end_matches('/');
        let leaf = path.rsplit('/').next().unwrap_or(path);
        if leaf.is_empty() {
            return None;
        }
        for ending in [
            String::new(),
            ".psd1".to_owned(),
            ".psm1".to_owned(),
            format!("/{leaf}.psd1"),
            format!("/{leaf}.psm1"),
        ] {
            let stated = path.contains('/') || ending.contains('/') || leaf.contains('.');
            if stated && let Some(found) = self.file(own, &format!("{path}{ending}")) {
                return Some(found);
            }
        }
        if path.contains('/') {
            return None;
        }
        // `Import-Module Store` finds a module of the name in the folders of the session.
        let named = self.modules.get(leaf)?;
        let (first, found) = named.iter().min()?;
        let alone = named.iter().all(|(path, _)| folder(path) == folder(first));
        alone.then_some(*found)
    }

    /// The file and all that it dot-sources at its top or loads as parts of a manifest.
    fn collect_closure(&self, file: u32) -> Vec<u32> {
        let mut found = vec![file];
        let mut seen: HashSet<u32> = found.iter().copied().collect();
        let mut at = 0;
        while let Some(script) = found.get(at).and_then(|file| self.files.get(file)) {
            at += 1;
            for &other in script.scopes[0].sourced.iter().chain(&script.loads) {
                if seen.insert(other) {
                    found.push(other);
                }
            }
        }
        found
    }

    fn closure(&self, file: u32) -> &[u32] {
        self.closures.get(&file).map_or(&[], Vec::as_slice)
    }

    /// The texts that an expression can give, as paths from the root with `/` in front, or as they
    /// are written.
    fn path_texts(
        &self,
        own: &str,
        at: At,
        text: &str,
        active: &mut Vec<(u32, String)>,
    ) -> Vec<String> {
        if active.len() > DEPTH {
            return Vec::new();
        }
        if let Some(word) = text.strip_prefix('\'') {
            return vec![plain(word)];
        }
        if let Some(name) = text.strip_prefix('$') {
            return self.path_variable(own, at, name, active);
        }
        let Some(inside) = text
            .strip_prefix('(')
            .and_then(|text| text.strip_suffix(')'))
        else {
            return Vec::new();
        };
        let pieces = parts(inside);
        let again = |at_piece: usize, active: &mut Vec<(u32, String)>| match pieces.get(at_piece) {
            Some(piece) => self.path_texts(own, at, piece, active),
            None => Vec::new(),
        };
        let joined = |texts: Vec<Vec<String>>, sign: &str| {
            let mut all = vec![String::new()];
            for (number, options) in texts.iter().enumerate() {
                let mut next = Vec::new();
                for start in &all {
                    for option in options {
                        next.push(if number == 0 || sign.is_empty() {
                            format!("{start}{option}")
                        } else {
                            let option = option.replace('\\', "/");
                            format!("{start}{sign}{}", option.trim_matches('/'))
                        });
                    }
                }
                next.truncate(PATHS);
                all = next;
            }
            all
        };
        match pieces[0] {
            "s" | "j" => {
                let texts = (1..pieces.len())
                    .map(|piece| again(piece, active))
                    .collect();
                joined(texts, if pieces[0] == "s" { "" } else { "/" })
            }
            "+" => {
                let (left, right) = (again(1, active), again(2, active));
                // Two lists of files, or a text behind a path.
                if left.iter().chain(&right).all(|path| path.starts_with('/')) {
                    left.into_iter().chain(right).collect()
                } else {
                    joined(vec![left, right], "")
                }
            }
            "," => (1..pieces.len())
                .flat_map(|piece| again(piece, active))
                .collect(),
            "[" => again(1, active),
            "r" => {
                let from = words(pieces.get(2).copied().unwrap_or_default());
                let to = words(pieces.get(3).copied().unwrap_or_default());
                let ([from], [to]) = (from.as_slice(), to.as_slice()) else {
                    return Vec::new();
                };
                let Ok(pattern) = regex::RegexBuilder::new(from)
                    .case_insensitive(true)
                    .build()
                else {
                    return Vec::new();
                };
                again(1, active)
                    .iter()
                    .map(|text| pattern.replace_all(text, to.as_str()).into_owned())
                    .collect()
            }
            "d" | "b" => again(1, active)
                .into_iter()
                .map(|path| {
                    let path = path.replace('\\', "/");
                    let path = path.trim_end_matches('/');
                    match (pieces[0], path.rsplit_once('/')) {
                        ("d", Some(("", _))) => "/".to_owned(),
                        ("d", Some((folder, _))) => folder.to_owned(),
                        ("d", None) => String::new(),
                        (_, Some((_, name))) => name.to_owned(),
                        (_, None) => path.to_owned(),
                    }
                })
                .collect(),
            "g" => {
                let folders = again(1, active);
                let filters = words(pieces.get(2).copied().unwrap_or_default());
                let deep = pieces.get(3) == Some(&"'r");
                self.listing(own, &folders, &filters, deep)
            }
            "." => {
                let of = pieces.get(1).copied().unwrap_or_default();
                let member = pieces.get(2).copied().unwrap_or_default();
                if of == "(. $myinvocation mycommand)" {
                    return match member {
                        "path" | "definition" | "source" => vec![format!("/{own}")],
                        "name" => again_name(own),
                        _ => Vec::new(),
                    };
                }
                if of == "$myinvocation" && member == "pscommandpath" {
                    return vec![format!("/{own}")];
                }
                let values = again(1, active);
                match member {
                    "fullname" | "path" | "providerpath" | "pspath" => values,
                    "directoryname" | "directory" | "parent" | "psparentpath" => values
                        .iter()
                        .map(|path| format!("/{}", folder(path).trim_start_matches('/')))
                        .collect(),
                    "name" => values.iter().flat_map(|path| again_name(path)).collect(),
                    _ => Vec::new(),
                }
            }
            "c" => {
                // `[IO.Path]::Combine($a, 'b')`
                let callee = pieces.get(1).copied().unwrap_or_default();
                match callee.strip_prefix("(: =io.path ") {
                    Some("combine)" | "join)" | "getfullpath)") => {
                        let texts = (2..pieces.len())
                            .map(|piece| again(piece, active))
                            .collect();
                        joined(texts, "/")
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    fn path_variable(
        &self,
        own: &str,
        at: At,
        name: &str,
        active: &mut Vec<(u32, String)>,
    ) -> Vec<String> {
        match name {
            "psscriptroot" => return vec![format!("/{}", folder(own))],
            "pscommandpath" => return vec![format!("/{own}")],
            _ => {}
        }
        let (file, scope) = at;
        for (number, scope) in self.scopes_around(file, scope, name) {
            let name = name.trim_start_matches("script:");
            let Some(values) = scope.values.get(name) else {
                continue;
            };
            let key = (number, name.to_owned());
            if active.contains(&key) {
                return Vec::new();
            }
            active.push(key);
            let mut found: Vec<String> = Vec::new();
            for (form, text) in values {
                if *form != "type" {
                    for path in
                        self.path_texts(own, (file, origin(scope, number, name)), text, active)
                    {
                        if !found.contains(&path) {
                            found.push(path);
                        }
                    }
                }
            }
            active.pop();
            return found;
        }
        Vec::new()
    }

    fn listing(
        &self,
        own: &str,
        folders: &[String],
        filters: &[String],
        deep: bool,
    ) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        for place in folders {
            let place = place.replace('\\', "/").to_lowercase();
            let place = match place.strip_prefix('/') {
                Some(place) => normal(place),
                None => normal(&format!("{}/{place}", folder(own))),
            };
            let Some(place) = place else {
                continue;
            };
            for path in self.paths.keys() {
                let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
                let inside = parent == place
                    || deep && (place.is_empty() || parent.starts_with(&format!("{place}/")));
                let listed = inside
                    && filters
                        .iter()
                        .any(|filter| fits(&filter.to_lowercase(), name));
                let matched = place.contains('*')
                    && path.matches('/').count() == place.matches('/').count()
                    && fits(&place, path);
                if listed || matched {
                    found.push(format!("/{path}"));
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    // Functions

    /// The scopes from the innermost one outwards; `$script:x` is only in the outermost.
    fn scopes_around(&self, file: u32, scope: u32, name: &str) -> Vec<(u32, &Scope<'a>)> {
        let Some(script) = self.files.get(&file) else {
            return Vec::new();
        };
        let mut scope = if name.starts_with("script:") {
            0
        } else {
            scope
        };
        let mut found = Vec::new();
        while let Some(own) = script.scopes.get(scope as usize) {
            found.push((scope, own));
            if scope == 0 || own.parent >= scope {
                break;
            }
            scope = own.parent;
        }
        found
    }

    /// The folder of the nearest manifest above a file.
    fn package(&self, index: &str) -> Option<String> {
        let mut place = folder(index);
        loop {
            if self.packages.contains(place) {
                return Some(place.to_owned());
            }
            if place.is_empty() {
                return None;
            }
            place = folder(place);
        }
    }

    fn path_of(&self, file: u32) -> &str {
        self.files
            .get(&file)
            .map_or("", |script| script.path.as_str())
    }

    /// The function of a name in the files of a module.
    fn exported(&self, file: u32, name: &str, depth: usize) -> Vec<u32> {
        let named = match self.given.get(&file) {
            Some(given) => given.get(name).cloned(),
            None => self.files.get(&file).and_then(|script| {
                let top = &script.scopes[0];
                let functions = top.functions.get(name).cloned().map(Named::Functions);
                functions.or_else(|| top.aliases.get(name).map(|meant| Named::Alias(meant)))
            }),
        };
        match named {
            Some(Named::Functions(functions)) => last(&functions),
            Some(Named::Alias(meant)) if depth < 5 => self.exported(file, meant, depth + 1),
            _ => Vec::new(),
        }
    }

    /// Whether a module keeps a function to itself: its manifest or `Export-ModuleMember` lists
    /// others.
    fn hidden(&self, file: u32, name: &str) -> bool {
        let leaves = |exports: &[&str]| {
            exports.is_empty()
                || exports
                    .iter()
                    .any(|&pattern| pattern == "?" || fits(pattern, name))
        };
        let own = self
            .files
            .get(&file)
            .map_or(&[][..], |script| &script.exports);
        let parts: Vec<&str> = self
            .closure(file)
            .iter()
            .filter(|&&part| part != file)
            .filter_map(|part| self.files.get(part))
            .flat_map(|part| part.exports.iter().copied())
            .collect();
        !leaves(own) || !leaves(&parts)
    }

    /// The functions of a name that an import gives.
    fn brought(&self, import: &Brought<'a>, name: &str) -> Option<(Proof, Vec<u32>)> {
        let mut name = Cow::Borrowed(name);
        if !import.prefix.is_empty() {
            // `Get-MyOrder` is `Get-Order` of the module.
            let (verb, noun) = name.split_once('-')?;
            name = Cow::Owned(format!("{verb}-{}", noun.strip_prefix(import.prefix)?));
        }
        let listed = import.listed.is_empty()
            || import.listed.split(';').any(|pattern| fits(pattern, &name));
        listed.then(|| self.given(import.file, &name, false))?
    }

    /// The functions of a name that a module gives, from its files or from those that a build
    /// merges into it.
    fn given(&self, file: u32, name: &str, inside: bool) -> Option<(Proof, Vec<u32>)> {
        let found = self.exported(file, name, 0);
        if !found.is_empty() {
            let by_alias = self
                .functions
                .get(name)
                .is_none_or(|own| !own.iter().any(|own| found.contains(&own.symbol)));
            return (inside || by_alias || !self.hidden(file, name)).then(|| sure(found));
        }
        let place = self.package(self.path_of(file))?;
        if folder(self.path_of(file)) != place {
            return None;
        }
        self.near(name, &place)
            .map(|found| (Confidence::Inferred, vec![found]))
    }

    /// The only function of a name below the folder of a manifest.
    fn near(&self, name: &str, place: &str) -> Option<u32> {
        let mut found = self
            .functions
            .get(name)?
            .iter()
            .filter(|function| !self.is_test(function.file))
            .filter(|function| self.package(self.path_of(function.file)).as_deref() == Some(place));
        let only = found.next()?;
        found.next().is_none().then_some(only.symbol)
    }

    /// The scripts that load a file; tests load it only for tests.
    fn loaders(&self, file: u32) -> impl Iterator<Item = &u32> {
        let test = self.is_test(file);
        let sessions = self.sessions.get(&file).into_iter().flatten();
        sessions.filter(move |&&session| test || !self.is_test(session))
    }

    fn is_test(&self, file: u32) -> bool {
        self.path_of(file).ends_with(".tests.ps1")
    }

    fn function(&self, name: &str, at: At, depth: usize) -> Option<(Proof, Vec<u32>)> {
        if depth > 5 {
            return None;
        }
        let (file, scope) = at;
        let own = self.path_of(file);
        if let Some((module, name)) = name.rsplit_once('\\') {
            return self.given(self.module(own, module)?, name, false);
        }
        for (_, scope) in self.scopes_around(file, scope, "") {
            if let Some(&meant) = scope.aliases.get(name)
                && meant != name
            {
                return self.function(meant, at, depth + 1);
            }
            if let Some(found) = scope.functions.get(name) {
                return Some(sure(last(found)));
            }
            for &source in scope.sourced.iter().rev() {
                let found = self.exported(source, name, 0);
                if !found.is_empty() {
                    return Some(sure(found));
                }
            }
            if let Some(module) = scope.module
                && let Some(found) = self.given(module, name, true)
            {
                return Some(found);
            }
            for module in scope.brought.iter().rev() {
                if let Some(found) = self.brought(module, name) {
                    return Some(found);
                }
                // A name that the module keeps to itself.
                if !self.exported(module.file, name, 0).is_empty() {
                    return None;
                }
            }
        }
        // Each script that loads this one gives its own functions; a test only to tests.
        let mut found: Vec<u32> = Vec::new();
        let mut proof = Confidence::Exact;
        for &session in self.loaders(file) {
            let own = self.exported(session, name, 0);
            let own = if own.is_empty() {
                let brought = &self.files.get(&session)?.scopes[0].brought;
                brought
                    .iter()
                    .rev()
                    .find_map(|module| self.brought(module, name))
            } else {
                Some(sure(own))
            };
            if let Some((own, symbols)) = own {
                proof = proof.max(own);
                found.extend(symbols);
            }
        }
        found.sort_unstable();
        found.dedup();
        if !found.is_empty() {
            let (own, found) = sure(found);
            return Some((proof.max(own), found));
        }
        if is_known_command(name) {
            return None;
        }
        if let Some(place) = self.package(own)
            && let Some(found) = self.near(name, &place)
        {
            return Some((Confidence::Inferred, vec![found]));
        }
        let candidates: Vec<u32> = self
            .functions
            .get(name)
            .into_iter()
            .flatten()
            .filter(|function| !self.is_test(function.file) && !self.hidden(function.file, name))
            .map(|function| function.symbol)
            .collect();
        match candidates.as_slice() {
            [only] => return Some((Confidence::Inferred, vec![*only])),
            [] => {}
            _ => return None,
        }
        let (_, meant) = self.aliases.get(name)?.first()?;
        let same = self
            .aliases
            .get(name)?
            .iter()
            .all(|(_, other)| other == meant);
        if !same || self.declared.contains(name) {
            return None;
        }
        let (_, found) = self.function(meant, at, depth + 1)?;
        Some((Confidence::Inferred, found))
    }

    /// A function that a manifest lists.
    fn listed(&self, file: u32, name: &str) -> Option<(Proof, Vec<u32>)> {
        let found = self.exported(file, name, 0);
        if !found.is_empty() {
            return Some(sure(found));
        }
        let found = self.near(name, folder(self.path_of(file)))?;
        Some((Confidence::Inferred, vec![found]))
    }

    /// A variable of the file, or of another file of the same module.
    fn variable(&self, index: &Index<'a>, name: &str, file: u32) -> Option<(Proof, Vec<u32>)> {
        let own = |file: u32| -> Option<u32> {
            let symbols = &index.facts(file)?.symbols;
            let at = symbols.iter().position(|symbol| {
                symbol.kind() == SymKind::Var
                    && symbol.parent.is_none()
                    && symbol.name.to_lowercase() == name
            })?;
            Some(index.base[file as usize] + at as u32)
        };
        if let Some(found) = own(file) {
            return Some((Confidence::Exact, vec![found]));
        }
        let mut found: Vec<u32> = self
            .together(file)
            .iter()
            .filter_map(|&other| own(other))
            .collect();
        found.sort_unstable();
        found.dedup();
        (!found.is_empty()).then(|| sure(found))
    }

    /// The files of the sessions that a file belongs to, those loaded last in front.
    fn together(&self, file: u32) -> Vec<u32> {
        let mut together: Vec<u32> = self.closure(file).iter().rev().copied().collect();
        for &session in self.loaders(file) {
            together.extend(self.closure(session).iter().rev());
            together.push(session);
        }
        let mut seen = HashSet::default();
        together.retain(|&file| seen.insert(file));
        together
    }

    // Types

    fn class(&self, name: &str, file: u32) -> Option<(Proof, usize)> {
        let found = self.named.get(name)?;
        if let [only] = found.as_slice()
            && self.classes[*only].file == file
        {
            return Some((Confidence::Exact, *only));
        }
        let of = |wanted: &dyn Fn(u32) -> bool| -> Vec<usize> {
            found
                .iter()
                .copied()
                .filter(|&class| wanted(self.classes[class].file))
                .collect()
        };
        if let Some(&own) = of(&|other| other == file).last() {
            return Some((Confidence::Exact, own));
        }
        let mut together = self.together(file);
        if !together.contains(&file) {
            together.push(file);
        }
        for own in 0..together.len() {
            let used = self.files.get(&together[own]).map(|own| &own.used);
            for &module in used.into_iter().flatten() {
                together.push(module);
                together.extend(self.closure(module));
            }
        }
        let loaded: HashSet<u32> = together.iter().copied().collect();
        let shared = of(&|other| loaded.contains(&other));
        match shared.as_slice() {
            [] => {}
            [only] => return Some((Confidence::Exact, *only)),
            // The class of the file that is loaded last stays.
            several => {
                let place = |class: usize| {
                    let file = self.classes[class].file;
                    together.iter().position(|&other| other == file)
                };
                let first = several.iter().copied().min_by_key(|&class| place(class))?;
                return Some((Confidence::Inferred, first));
            }
        }
        if let Some(place) = self.package(self.path_of(file))
            && let [only] =
                of(&|other| self.package(self.path_of(other)).as_ref() == Some(&place)).as_slice()
        {
            return Some((Confidence::Inferred, *only));
        }
        match found.as_slice() {
            [only] => Some((Confidence::Inferred, *only)),
            _ => None,
        }
    }

    /// The class of a method around a place.
    fn around(&self, at: At) -> Option<usize> {
        let (file, scope) = at;
        let scopes = self.scopes_around(file, scope, "");
        let (_, own) = scopes.iter().find(|(_, scope)| scope.kind == "class")?;
        Some(self.class(own.given, file)?.1)
    }

    /// A class and its bases in the tree.
    fn lineage(&self, class: usize) -> Vec<usize> {
        let mut chain = vec![class];
        while let Some(&last) = chain.last() {
            let base = self.classes[last]
                .bases
                .iter()
                .find_map(|base| self.class(base, self.classes[last].file));
            match base {
                Some((_, base)) if !chain.contains(&base) => chain.push(base),
                _ => break,
            }
        }
        chain
    }

    /// The overloads of a method: those of the class and of its bases that it does not replace.
    fn methods(&self, class: usize, name: &str) -> Vec<&Method<'a>> {
        let mut found: Vec<&Method> = Vec::new();
        for class in self.lineage(class) {
            for method in &self.classes[class].methods {
                let own = method.name == name && !method.constructor;
                if own
                    && !found
                        .iter()
                        .any(|known| known.parameters == method.parameters)
                {
                    found.push(method);
                }
            }
        }
        found
    }

    fn arguments<'t>(&self, at: At, texts: impl Iterator<Item = &'t str>) -> Vec<Option<String>> {
        texts
            .map(|text| self.value(at, text, &mut Seen::default()))
            .collect()
    }

    /// The type in front of a member. `[Cart]::Max` belongs to the type, `[Cart].Name` to its
    /// description.
    fn owner(&self, at: At, sign: &str, text: &str, seen: &mut Seen) -> Option<String> {
        let owner = self.value(at, text, seen)?;
        match (sign, owner.strip_prefix('=')) {
            (":", Some(name)) => Some(name.to_owned()),
            (".", None) => Some(owner),
            _ => None,
        }
    }

    fn field(&self, class: usize, name: &str) -> Option<&Field<'a>> {
        self.lineage(class).into_iter().find_map(|class| {
            self.classes[class]
                .fields
                .iter()
                .find(|field| field.name == name)
        })
    }

    /// The type of an expression as it is written; `=cart` for the type itself.
    fn value(&self, at: At, text: &str, seen: &mut Seen) -> Option<String> {
        if seen.depth > DEPTH {
            return None;
        }
        seen.depth += 1;
        let value = self.known_value(at, text, seen);
        seen.depth -= 1;
        value
    }

    fn known_value(&self, at: At, text: &str, seen: &mut Seen) -> Option<String> {
        if text.starts_with('\'') || text.starts_with("(s ") {
            return Some("string".to_owned());
        }
        if let Some(name) = text.strip_prefix(':') {
            return Some(name.to_owned());
        }
        if text.starts_with('=') || text == "#null" {
            return Some(text.to_owned());
        }
        if let Some(name) = text.strip_prefix('$') {
            return self.variable_type(at, name, seen);
        }
        let pieces = parts(text.strip_prefix('(')?.strip_suffix(')')?);
        match pieces[0] {
            "." | ":" => {
                let owner = self.owner(at, pieces[0], pieces.get(1)?, seen)?;
                let row = element(&owner);
                let name = *pieces.get(2)?;
                if row != owner && OF_LISTS.contains(&name) {
                    return None;
                }
                let (_, class) = self.class(row, at.0)?;
                let field = self.field(class, name)?;
                if self.classes[class].kind == "enum" {
                    return Some(owner);
                }
                match field.written {
                    "" => None,
                    written if row != owner && element(written) == written => {
                        Some(format!("{written}[]"))
                    }
                    written => Some(written.to_owned()),
                }
            }
            "[" => {
                let held = self.value(at, pieces.get(1)?, seen)?;
                let one = element(&held);
                (one != held).then(|| one.to_owned())
            }
            "c" => {
                let callee = parts(pieces.get(1)?.strip_prefix('(')?.strip_suffix(')')?);
                let [sign, owner, name] = callee.as_slice() else {
                    return None;
                };
                let owner = self.owner(at, sign, owner, seen)?;
                let (_, class) = self.class(&owner, at.0)?;
                let mut results: Vec<&str> = self
                    .methods(class, name)
                    .iter()
                    .map(|method| method.result)
                    .collect();
                results.dedup();
                match results.as_slice() {
                    [only] if !only.is_empty() => Some((*only).to_owned()),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn variable_type(&self, at: At, name: &str, seen: &mut Seen) -> Option<String> {
        let (file, scope) = at;
        if name == "this" {
            let scopes = self.scopes_around(file, scope, "");
            // A script block in a method can run for another object.
            let (_, own) = scopes
                .iter()
                .find(|(_, scope)| matches!(scope.kind, "class" | "block"))?;
            return (own.kind == "class").then(|| own.given.to_owned());
        }
        let bare = name.trim_start_matches("script:");
        for (number, own) in self.scopes_around(file, scope, name) {
            if let Some(values) = own.values.get(bare) {
                if let Some((_, stated)) = values.iter().find(|(form, _)| *form == "type") {
                    return Some((*stated).to_owned());
                }
                let key = (number, bare.to_owned());
                if let Some(known) = seen.known.get(&key) {
                    return known.clone();
                }
                // A value that is made from the variable itself stays open.
                seen.known.insert(key.clone(), None);
                let mut found: Vec<Option<String>> = Vec::new();
                for (form, text) in values {
                    let place = origin(own, number, bare);
                    let mut value = self.value((file, place), text, seen);
                    if *form == "element" {
                        value = value.map(|value| element(&value).to_owned());
                    }
                    if value.as_deref() != Some("#null") && !found.contains(&value) {
                        found.push(value);
                    }
                    if found.len() > 1 {
                        break;
                    }
                }
                let result = match found.as_slice() {
                    [only] => only.clone(),
                    _ => None,
                };
                seen.known.insert(key, result.clone());
                return result;
            }
            // A method sees the variables of the file only with their scope.
            if own.kind == "method" {
                return None;
            }
        }
        None
    }

    /// The overload that takes the arguments: by count, then by the stated types; one of several
    /// that fit alike is not certain.
    fn chosen(
        &self,
        file: u32,
        methods: &[&Method<'a>],
        arguments: &[Option<String>],
        proof: Proof,
    ) -> Option<Outcome> {
        let mut same: Vec<&Method> = methods
            .iter()
            .copied()
            .filter(|method| method.parameters.len() == arguments.len())
            .collect();
        if same.is_empty() {
            // The parser of PowerShell itself reports no wrong count: another overload is missing.
            return None;
        }
        if same.len() > 1 {
            let ranks: Vec<i32> = same
                .iter()
                .map(|method| self.rank(file, method, arguments))
                .collect();
            let best = ranks.iter().max().copied()?;
            let mut rank = ranks.iter();
            same.retain(|_| rank.next() == Some(&best));
        }
        let proof = if same.len() > 1 {
            Confidence::Inferred
        } else {
            proof
        };
        let targets: Vec<(u32, Confidence)> = same
            .iter()
            .filter_map(|method| method.symbol)
            .map(|symbol| (symbol, proof))
            .collect();
        (!targets.is_empty()).then(|| Outcome::Targets(targets.into(), proof))
    }

    fn rank(&self, file: u32, method: &Method<'a>, arguments: &[Option<String>]) -> i32 {
        let mut sum = 0;
        for (argument, &wanted) in arguments.iter().zip(&method.parameters) {
            let Some(given) = argument.as_deref() else {
                continue;
            };
            let given = given.trim_start_matches('=');
            if wanted == "object" || given == "#null" {
                continue;
            }
            let fits = given == wanted
                || self.class(given, file).is_some_and(|(_, class)| {
                    self.lineage(class).iter().any(|&class| {
                        self.named
                            .get(wanted)
                            .is_some_and(|named| named.contains(&class))
                    })
                });
            sum += match fits {
                true if given == wanted => 3,
                true => 2,
                false => -5,
            };
        }
        sum
    }
}

/// The declaration that stays: the last one, with those under a condition behind it.
fn last(functions: &[(u32, bool)]) -> Vec<u32> {
    let fixed = functions.iter().rposition(|(_, conditional)| !conditional);
    functions[fixed.unwrap_or(0)..]
        .iter()
        .map(|(symbol, _)| *symbol)
        .collect()
}

/// One declaration is certain, several are possible.
fn sure(found: Vec<u32>) -> (Proof, Vec<u32>) {
    let proof = if found.len() == 1 {
        Confidence::Exact
    } else {
        Confidence::Inferred
    };
    (proof, found)
}

/// Where the value of a variable is read: the rows of a pipeline stand in front of the block.
fn origin(scope: &Scope, number: u32, name: &str) -> u32 {
    if name == "_" { scope.parent } else { number }
}

fn again_name(path: &str) -> Vec<String> {
    vec![path.rsplit('/').next().unwrap_or(path).to_owned()]
}

/// Commands and aliases that PowerShell and Pester bring along: a function of the same name in a
/// file that nothing loads does not stand for them.
fn is_known_command(name: &str) -> bool {
    if KNOWN.contains(&name) {
        return true;
    }
    let Some((verb, noun)) = name.split_once('-') else {
        return false;
    };
    NOUNS
        .iter()
        .any(|(own, verbs)| *own == noun && verbs.contains(&verb))
}

const KNOWN: [&str; 119] = [
    "%",
    "?",
    "ac",
    "cat",
    "cd",
    "chdir",
    "clc",
    "clear",
    "clhy",
    "cli",
    "clp",
    "cls",
    "clv",
    "compare",
    "copy",
    "cp",
    "cpi",
    "cpp",
    "cvpa",
    "dbp",
    "del",
    "diff",
    "dir",
    "ebp",
    "echo",
    "epal",
    "epcsv",
    "erase",
    "etsn",
    "exsn",
    "fc",
    "fhx",
    "fl",
    "foreach",
    "ft",
    "fw",
    "gal",
    "gbp",
    "gc",
    "gcb",
    "gci",
    "gcm",
    "gcs",
    "gdr",
    "gerr",
    "ghy",
    "gi",
    "gin",
    "gjb",
    "gl",
    "gm",
    "gmo",
    "gp",
    "gps",
    "gpv",
    "group",
    "gsn",
    "gsv",
    "gtz",
    "gu",
    "gv",
    "h",
    "help",
    "history",
    "icm",
    "iex",
    "ihy",
    "ii",
    "ipal",
    "ipcsv",
    "ipmo",
    "irm",
    "iwr",
    "kill",
    "ls",
    "man",
    "md",
    "measure",
    "mi",
    "mkdir",
    "more",
    "mount",
    "move",
    "mp",
    "mv",
    "nal",
    "ndr",
    "ni",
    "nmo",
    "nsn",
    "nv",
    "ogv",
    "oh",
    "popd",
    "prompt",
    "ps",
    "pushd",
    "pwd",
    "r",
    "rbp",
    "rcjb",
    "rm",
    "rmdir",
    "sal",
    "select",
    "sleep",
    "sort",
    "tee",
    "type",
    "where",
    "write",
    "describe",
    "context",
    "it",
    "beforeall",
    "beforeeach",
    "afterall",
    "aftereach",
    "mock",
];

const NOUNS: [(&str, &[&str]); 118] = [
    ("acl", &["get", "set"]),
    (
        "alias",
        &["export", "get", "import", "new", "remove", "set"],
    ),
    ("authenticodesignature", &["get", "set"]),
    ("breakpoint", &["disable", "enable", "get", "remove", "set"]),
    ("childitem", &["get"]),
    ("clipboard", &["get", "set"]),
    ("clixml", &["convertfrom", "convertto", "export", "import"]),
    ("cmsmessage", &["get", "protect", "unprotect"]),
    ("command", &["get", "invoke", "measure", "show", "trace"]),
    ("computer", &["rename", "restart", "stop"]),
    ("computerinfo", &["get"]),
    ("connection", &["test"]),
    ("content", &["add", "clear", "get", "set"]),
    ("credential", &["get"]),
    ("csv", &["convertfrom", "convertto", "export", "import"]),
    ("culture", &["get"]),
    ("custom", &["format"]),
    ("date", &["get", "set"]),
    ("debugger", &["wait"]),
    ("default", &["out"]),
    ("error", &["get", "write"]),
    ("event", &["get", "new", "remove", "wait"]),
    ("eventsubscriber", &["get"]),
    ("executionpolicy", &["get", "set"]),
    ("experimentalfeature", &["disable", "enable", "get"]),
    ("expression", &["invoke"]),
    ("file", &["out", "unblock"]),
    ("filecatalog", &["new", "test"]),
    ("filehash", &["get"]),
    ("formatdata", &["export", "get", "update"]),
    ("gridview", &["out"]),
    ("guid", &["new"]),
    ("help", &["get", "save", "update"]),
    ("hex", &["format"]),
    ("history", &["add", "clear", "get", "invoke"]),
    ("host", &["clear", "get", "out", "read", "write"]),
    ("html", &["convertto"]),
    ("information", &["write"]),
    (
        "item",
        &[
            "clear", "copy", "get", "invoke", "move", "new", "remove", "rename", "set",
        ],
    ),
    (
        "itemproperty",
        &[
            "clear", "copy", "get", "move", "new", "remove", "rename", "set",
        ],
    ),
    ("itempropertyvalue", &["get"]),
    (
        "job",
        &["debug", "get", "receive", "remove", "start", "stop", "wait"],
    ),
    ("json", &["convertfrom", "convertto", "test"]),
    ("list", &["format"]),
    ("localizeddata", &["import"]),
    ("location", &["get", "pop", "push", "set"]),
    ("markdown", &["convertfrom", "show"]),
    ("markdownoption", &["get", "set"]),
    ("member", &["add", "get"]),
    (
        "module",
        &[
            "get",
            "import",
            "new",
            "remove",
            "install",
            "find",
            "save",
            "update",
            "uninstall",
            "publish",
        ],
    ),
    ("modulemanifest", &["new", "test", "update"]),
    ("modulemember", &["export"]),
    ("null", &["out"]),
    (
        "object",
        &[
            "compare", "foreach", "group", "measure", "new", "select", "sort", "tee", "where",
        ],
    ),
    ("output", &["write"]),
    ("packageprovider", &["find", "get", "import", "install"]),
    ("packagesource", &["get", "register", "set", "unregister"]),
    ("path", &["convert", "join", "resolve", "split", "test"]),
    ("pfxcertificate", &["get"]),
    (
        "process",
        &["debug", "enter", "exit", "get", "start", "stop", "wait"],
    ),
    ("progress", &["write"]),
    (
        "psbreakpoint",
        &["disable", "enable", "get", "remove", "set"],
    ),
    ("pscallstack", &["get"]),
    ("psdebug", &["set"]),
    ("psdrive", &["get", "new", "remove"]),
    ("pshostprocess", &["enter", "exit"]),
    ("pshostprocessinfo", &["get"]),
    ("psprovider", &["get"]),
    ("psreadlinekeyhandler", &["get", "remove", "set"]),
    ("psreadlineoption", &["get", "set"]),
    ("psrepository", &["get", "register", "set", "unregister"]),
    (
        "psresource",
        &[
            "find",
            "get",
            "install",
            "publish",
            "save",
            "uninstall",
            "update",
        ],
    ),
    ("psrolecapabilityfile", &["new"]),
    (
        "pssession",
        &[
            "connect",
            "disconnect",
            "enter",
            "exit",
            "export",
            "get",
            "import",
            "new",
            "receive",
            "remove",
        ],
    ),
    (
        "pssessionconfiguration",
        &["disable", "enable", "get", "register", "set", "unregister"],
    ),
    ("pssessionconfigurationfile", &["new", "test"]),
    ("pssessionoption", &["new"]),
    ("pstransportoption", &["new"]),
    ("random", &["get"]),
    ("restmethod", &["invoke"]),
    ("runspace", &["debug", "get"]),
    ("runspacedebug", &["disable", "enable", "get"]),
    (
        "script",
        &["find", "install", "save", "update", "uninstall", "publish"],
    ),
    ("scriptblock", &["get"]),
    ("scriptfileinfo", &["new", "test", "update"]),
    ("secrets", &["get"]),
    ("securerandom", &["get"]),
    ("securestring", &["convertfrom", "convertto"]),
    (
        "service",
        &[
            "get", "new", "remove", "restart", "resume", "set", "start", "stop", "suspend",
        ],
    ),
    ("sleep", &["start"]),
    ("strictmode", &["set"]),
    ("string", &["convertfrom", "out", "select"]),
    ("stringdata", &["convertfrom"]),
    ("table", &["format"]),
    ("temporaryfile", &["new"]),
    ("timespan", &["new"]),
    ("timezone", &["get", "set"]),
    ("tracesource", &["get", "set"]),
    ("transcript", &["start", "stop"]),
    ("type", &["add"]),
    ("typedata", &["get", "remove", "update"]),
    ("uiculture", &["get"]),
    ("unique", &["get"]),
    ("uptime", &["get"]),
    ("variable", &["clear", "get", "new", "remove", "set"]),
    ("verb", &["get"]),
    ("warning", &["write"]),
    ("debug", &["write"]),
    ("verbose", &["write"]),
    ("webrequest", &["invoke"]),
    ("wide", &["format"]),
    ("winevent", &["get", "new"]),
    ("xml", &["convertto", "select"]),
    ("mockcalled", &["assert"]),
    ("verifiablemock", &["assert"]),
    ("pester", &["invoke"]),
    ("itresult", &["set"]),
    ("shouldoperator", &["add", "get"]),
];
