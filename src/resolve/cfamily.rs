//! C, C++ and Objective-C module rules (`docs/documentation.md`, Languages): every file is a module;
//! `#include` and `#import` resolve relative to the file, the root, manifest include directories
//! (`CMakeLists.txt`, `compile_commands.json`) and `include/`, `src/`; included headers are
//! visible transitively; references to declarations prefer their definition, the header's paired
//! implementation file first; C++ `ns::name` and `Type::member` resolve by qualified suffix.

use super::Ids;
use super::{Imports, Index, Outcome, modules, scope_chain};
use crate::domain::facts::{FLAG_DECLARATION, Facts, Ref, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::{Confidence, has_qualified_suffix};
use std::borrow::Cow;

/// Transitive include depth and the most headers made visible to one file.
const MAX_INCLUDE_DEPTH: usize = 6;
const MAX_VISIBLE_FILES: usize = 256;

pub(super) fn is_cfamily(file_type: Option<FileType>) -> bool {
    matches!(
        file_type,
        Some(FileType::C | FileType::Cpp | FileType::ObjC)
    )
}

/// Module key of a C-family file.
pub(super) fn file_key(path: &str) -> String {
    format!("file:{path}")
}

/// Root-relative include directories from every manifest: CMake directories relative to their
/// `CMakeLists.txt`, absolute `compile_commands.json` directories mapped onto the longest root
/// directory they end with.
pub(super) fn include_dirs(
    files: &[crate::domain::corpus::FileRecord],
    surfaces: &[Option<super::surface::Surface<'_>>],
) -> Vec<String> {
    let mut root_dirs: Vec<&str> = files
        .iter()
        .map(|file| modules::parent_dir(&file.path))
        .collect();
    root_dirs.sort_unstable();
    root_dirs.dedup();
    let mut dirs: Vec<String> = Vec::new();
    for (file, surface) in files.iter().zip(surfaces) {
        let Some(manifest) = surface
            .as_ref()
            .and_then(|surface| surface.manifest.as_ref())
        else {
            continue;
        };
        // A package manifest holds its `exports` there.
        if crate::domain::role::file_name(&file.path) == "package.json" {
            continue;
        }
        let base = modules::parent_dir(&file.path);
        for dir in &manifest.include_dirs {
            let relative = if dir.starts_with('/') {
                root_dirs
                    .iter()
                    .filter(|candidate| {
                        !candidate.is_empty()
                            && dir
                                .trim_end_matches('/')
                                .ends_with(&format!("/{candidate}"))
                    })
                    .max_by_key(|candidate| candidate.len())
                    .map(|candidate| (*candidate).to_owned())
            } else {
                Some(normalize(&join(base, dir)))
            };
            if let Some(relative) = relative
                && !dirs.contains(&relative)
            {
                dirs.push(relative);
            }
        }
    }
    dirs
}

fn join(base: &str, path: &str) -> String {
    match (base.is_empty(), path) {
        (_, ".") => base.to_owned(),
        (true, _) => path.to_owned(),
        _ => format!("{base}/{path}"),
    }
}

/// Resolves `.` and `..` segments.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

impl Index<'_> {
    /// The constant that a bare name means: of an enum without `class` that the file sees, at the
    /// top, in a namespace or in a type around the reference.
    pub(super) fn enumerator(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let name = reference.name.as_str();
        let around: Vec<u32> = self
            .facts(file)
            .map(|facts| scope_chain(facts, reference.scope))
            .into_iter()
            .flatten()
            .map(|local| self.base[file as usize] + local)
            .collect();
        // `Reader::kEof`, `leveldb::kInfo`
        let stated = reference.qualifier.as_deref();
        let stated = stated.map(|text| text.trim_start_matches("::").replace("::", "."));
        let mut certain = true;
        let mut listed = |elsewhere: bool| -> Option<Ids> {
            let found = self
                .by_name
                .get(name)?
                .iter()
                .copied()
                .filter(|&symbol| {
                    let own = &self.symbols[symbol as usize];
                    let Some(list) = self.symbols.get(own.parent as usize) else {
                        return false;
                    };
                    let scoped = ["enum class", "enum struct"]
                        .iter()
                        .any(|head| list.signature.contains(head));
                    let place = self.symbols.get(list.parent as usize);
                    own.kind == SymKind::Const
                        && list.kind == SymKind::Enum
                        && !scoped
                        && (own.file == file
                            || self.cfamily_include_visible(file, own.file)
                            || elsewhere && is_cfamily(self.file_type(own.file)))
                        && match (&stated, place) {
                            (Some(stated), place) => place.is_some_and(|place| {
                                has_qualified_suffix(&place.qualified, stated)
                            }),
                            (None, None) => true,
                            (None, Some(place)) => {
                                // `void Reader::Read()` outside of its class.
                                let inside = around.contains(&list.parent)
                                    || around.iter().any(|&symbol| {
                                        let own = &self.symbols[symbol as usize];
                                        own.qualified.contains(place.name.as_str())
                                    });
                                // Another namespace needs a `using`, which is not read.
                                certain &= inside;
                                inside || place.kind == SymKind::Mod
                            }
                        }
                })
                .collect();
            Some(found)
        };
        let mut found = listed(false)?;
        // `#import <Lib/Lib.h>` names a header that a build lays out: one constant of that name.
        if found.is_empty() && stated.is_none() {
            found = listed(true)?;
            found.truncate(if found.len() == 1 { 1 } else { 0 });
            certain = false;
        }
        if found.is_empty()
            || self
                .binding(file, reference.scope, name, reference.line, reference.byte)
                .is_some()
        {
            return None;
        }
        let confidence = match found.len() {
            1 if certain => Confidence::Exact,
            _ => Confidence::Inferred,
        };
        Some(Outcome::Targets(
            found
                .into_iter()
                .map(|symbol| (symbol, confidence))
                .collect(),
            confidence,
        ))
    }

    /// Files an include of `file` names, if they are in the root.
    pub(super) fn include_target(&self, file: u32, spec: &str) -> Option<u32> {
        let (system, path) = match spec.strip_prefix("sys:") {
            Some(path) => (true, path),
            None => (false, spec),
        };
        let dir = modules::parent_dir(&self.input.files[file as usize].path);
        let mut candidates: Vec<String> = Vec::new();
        if !system {
            candidates.push(normalize(&join(dir, path)));
            candidates.push(normalize(path));
        }
        candidates.extend(
            self.include_dirs
                .iter()
                .map(|include| normalize(&join(include, path))),
        );
        if !system {
            candidates.push(normalize(&format!("include/{path}")));
            candidates.push(normalize(&format!("src/{path}")));
        }
        candidates
            .iter()
            .find_map(|candidate| self.path_index.get(candidate.as_str()).copied())
            .or_else(|| self.include_by_suffix(system, path))
            .filter(|&target| target != file)
    }

    /// Header search paths the tree does not declare (Xcode targets, framework-style
    /// `<Kit/Header.h>`): the unique file whose path ends with the include path. System includes
    /// qualify only with a directory part, so `<string.h>` never binds to a local `string.h`.
    pub(super) fn include_by_suffix(&self, system: bool, path: &str) -> Option<u32> {
        let path = normalize(path);
        if system && !path.contains('/') {
            return None;
        }
        let name = path.rsplit('/').next()?;
        let suffix = format!("/{path}");
        let mut found = self
            .name_index
            .get(name)?
            .iter()
            .copied()
            .filter(|&candidate| {
                let candidate_path = self.input.files[candidate as usize].path.as_str();
                candidate_path == path || candidate_path.ends_with(&suffix)
            });
        let first = found.next()?;
        found.next().is_none().then_some(first)
    }

    /// Direct includes as files, external system headers as dependencies, the transitive closure
    /// of included files as visible modules.
    pub(super) fn cfamily_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            match self.include_target(file, &import.spec) {
                Some(target) => imports.file(target),
                None => {
                    // `<boost/x.hpp>` names a dependency; `<stdio.h>` is the platform.
                    if let Some(path) = import.spec.strip_prefix("sys:")
                        && let Some((library, _)) = path.split_once('/')
                        && !matches!(
                            library,
                            "sys" | "bits" | "linux" | "arpa" | "netinet" | "net" | "mach"
                        )
                    {
                        imports.externals.push(library.to_owned());
                    }
                }
            }
        }
        let mut visible: Ids = Ids::new();
        let mut frontier: Ids = smallvec::smallvec![file];
        for _ in 0..MAX_INCLUDE_DEPTH {
            let mut next = Vec::new();
            for &current in &frontier {
                for &target in &self.includes[current as usize] {
                    if target != file
                        && !visible.contains(&target)
                        && visible.len() < MAX_VISIBLE_FILES
                    {
                        visible.push(target);
                        next.push(target);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next.into();
        }
        for target in visible {
            let module = self.module_of(target);
            imports.globs.push(module);
            imports.modules.push(module);
        }
    }

    /// The definition a reference to a declaration means, where there is one.
    pub(super) fn definition_of(&self, declaration: u32) -> Option<u32> {
        match self.definitions_of(declaration).as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    }

    /// The definitions a reference to a declaration means: those of the same name, kind, owner and
    /// parameters, preferring the declaring header's paired implementation file. Several are the
    /// forms of one function for several platforms, in branches of one file or in files of their own
    /// (`src/unix/core.c`, `src/win/handle.c`).
    pub(super) fn definitions_of(&self, declaration: u32) -> Ids {
        let Some(symbol) = self.symbols.get(declaration as usize) else {
            return Ids::new();
        };
        if symbol.flags & FLAG_DECLARATION == 0 || !is_cfamily(self.file_type(symbol.file)) {
            return Ids::new();
        }
        let owner = Self::normalized_owner(&self.owner_name(declaration));
        let definitions: Ids = self
            .by_name
            .get(symbol.name.as_str())
            .into_iter()
            .flatten()
            .copied()
            .filter(|&candidate| {
                let other = &self.symbols[candidate as usize];
                other.flags & FLAG_DECLARATION == 0
                    && if symbol.kind.is_callable() {
                        matches!(other.kind, SymKind::Fn | SymKind::Method)
                    } else {
                        other.kind == symbol.kind
                    }
                    && is_cfamily(self.file_type(other.file))
                    && Self::normalized_owner(&self.owner_name(candidate)) == owner
            })
            .collect();
        match definitions.as_slice() {
            [] | [_] => definitions,
            // C has no overloads: every definition of the name is a form of the one function.
            several
                if several.iter().all(|&candidate| {
                    let file = self.symbols[candidate as usize].file;
                    self.file_type(file) == Some(FileType::C)
                }) =>
            {
                self.platform_forms(declaration, definitions)
            }
            several => {
                // Overloads: the definition with the declaration's parameter count.
                let count = |candidate: u32| {
                    let other = &self.symbols[candidate as usize];
                    super::parameter_count(self.header(candidate), &other.name)
                        .map(|(_, total, _)| total)
                };
                let declared = count(declaration);
                let several: Ids = several
                    .iter()
                    .copied()
                    .filter(|&candidate| count(candidate) == declared)
                    .collect();
                if several.len() < 2 {
                    return several;
                }
                // `Compare(Slice, Slice)` beside `Compare(Key, Key)`: the same parameter types.
                let types = |candidate: u32| {
                    let other = &self.symbols[candidate as usize];
                    parameter_types(self.header(candidate), &other.name)
                };
                let written = types(declaration);
                let same = |candidate: &u32| written.is_some() && types(*candidate) == written;
                let same: Ids = several.iter().copied().filter(same).collect();
                if same.len() == 1 {
                    return same;
                }
                if !same.is_empty() {
                    return self.platform_forms(declaration, same);
                }
                // Other types are other overloads, unless one file alone stands for the header.
                let mut forms = self.platform_forms(declaration, several);
                if forms.len() > 1 {
                    forms.clear();
                }
                forms
            }
        }
    }

    /// The forms of one function for several platforms that a header can mean; nothing where they
    /// are too many to say so.
    fn platform_forms(&self, declaration: u32, several: Ids) -> Ids {
        const PLATFORMS: usize = 12;
        let path = |id: u32| {
            self.input.files[self.symbols[id as usize].file as usize]
                .path
                .as_str()
        };
        let home = path(declaration);
        let stem = stem(home);
        let paired: Ids = several
            .iter()
            .copied()
            .filter(|&candidate| stem == self::stem(path(candidate)))
            .collect();
        if paired.len() == 1 {
            return paired;
        }
        // What a file keeps to itself defines nothing for the header of another one.
        let mut forms = if paired.is_empty() { several } else { paired };
        let tested = self.is_test(declaration);
        forms.retain(|&mut form| {
            let hidden = self.symbols[form as usize].signature.contains("static ");
            path(form) == home || !hidden && (tested || !self.is_test(form))
        });
        // A copy of the library elsewhere is another program.
        let shared = |id: u32| {
            let folders = modules::parent_dir(home).split('/');
            let others = modules::parent_dir(path(id)).split('/');
            folders
                .zip(others)
                .take_while(|(one, other)| one == other)
                .count()
        };
        let nearest = forms.iter().map(|&form| shared(form)).max();
        forms.retain(|&mut form| Some(shared(form)) == nearest);
        if forms.len() > PLATFORMS {
            forms.clear();
        }
        forms
    }

    /// Owning type name of a member: its parent type (with enclosing types) or its `Type::`
    /// qualifier. A local class named like a nested class (`Handler` in a test function versus
    /// `WriteBatch::Handler`) never owns the other's methods.
    pub(super) fn owner_name(&self, symbol: u32) -> Cow<'_, str> {
        let symbol_record = &self.symbols[symbol as usize];
        if symbol_record.parent != super::NONE {
            let parent = &self.symbols[symbol_record.parent as usize];
            if parent.kind.is_type() {
                return if is_cfamily(self.file_type(parent.file)) {
                    Cow::Owned(self.type_chain_name(symbol_record.parent))
                } else {
                    Cow::Borrowed(parent.name.as_str())
                };
            }
        }
        self.facts(symbol_record.file)
            .and_then(|facts| {
                facts
                    .symbols
                    .get((symbol - self.base[symbol_record.file as usize]) as usize)
            })
            .map_or(Cow::Borrowed(""), |local| {
                Cow::Borrowed(local.owner.as_str())
            })
    }

    /// Whether a class stands in a function, where alone it has its name.
    pub(super) fn is_local_class(&self, class: u32) -> bool {
        let around = self.symbols.get(class as usize).map(|class| class.parent);
        around
            .and_then(|around| self.symbols.get(around as usize))
            .is_some_and(|around| around.kind.is_callable())
    }

    /// Leaves out what overrides none of the called methods: `Compare(InternalKey)` beside
    /// `Compare(Slice) override` runs for no call through the base.
    pub(super) fn cpp_retain_overrides(&self, called: &[u32], members: &mut Ids) {
        let types = |symbol: u32| {
            let name = &self.symbols[symbol as usize].name;
            parameter_types(self.header(symbol), name)
        };
        let called: Option<Vec<Vec<String>>> = called.iter().map(|&base| types(base)).collect();
        let Some(called) = called else { return };
        members.retain(|&mut member| types(member).is_none_or(|own| called.contains(&own)));
    }

    /// Owner name without template arguments: `SkipList<Key, C>::Iterator` and
    /// `SkipList::Iterator` are the same nested owner for declaration/definition pairing.
    pub(super) fn normalized_owner(owner: &str) -> String {
        let mut out = String::with_capacity(owner.len());
        let mut depth = 0usize;
        for ch in owner.chars() {
            match ch {
                '<' => depth += 1,
                '>' => depth = depth.saturating_sub(1),
                _ if depth == 0 => out.push(ch),
                _ => {}
            }
        }
        out
    }

    /// Qualified type name inside the C-family file set, excluding the namespace (C++ writes
    /// `DBImpl::Put` inside `namespace leveldb`): enclosing nested types and the `Outer::Type`
    /// qualifier of an out-of-line nested definition.
    pub(super) fn type_chain_name(&self, type_symbol: u32) -> String {
        let mut parts: Vec<&str> = Vec::new();
        let mut current = type_symbol;
        let mut prefix: Option<String> = None;
        for _ in 0..32 {
            let record = &self.symbols[current as usize];
            parts.push(record.name.as_str());
            if record.parent != super::NONE {
                let parent = &self.symbols[record.parent as usize];
                if parent.kind.is_type() {
                    current = record.parent;
                    continue;
                }
            }
            if let Some(facts) = self.facts(record.file) {
                let local = (current - self.base[record.file as usize]) as usize;
                if let Some(owner) = facts
                    .symbols
                    .get(local)
                    .map(|symbol| symbol.owner.as_ref())
                    .filter(|owner| !owner.is_empty())
                {
                    prefix = Some(owner.to_string());
                }
            }
            break;
        }
        parts.reverse();
        let joined = parts.join("::");
        match prefix {
            Some(prefix) => format!("{prefix}::{joined}"),
            None => joined,
        }
    }

    /// `Limiter::Max()` in a file with a class `Limiter` of its own means that one, whatever other
    /// files name so.
    pub(super) fn retain_own_class(&self, file: u32, qualifier: &str, found: &mut Ids) {
        let own = |symbol: u32| self.symbols[symbol as usize].file == file;
        if found.len() < 2
            || self.file_type(file) != Some(FileType::Cpp)
            || !found.iter().any(|&member| own(member))
        {
            return;
        }
        let class = qualifier.rsplit("::").next().unwrap_or(qualifier);
        let declared = self.by_name.get(class).is_some_and(|symbols| {
            symbols
                .iter()
                .any(|&symbol| own(symbol) && self.symbols[symbol as usize].kind.is_type())
        });
        if declared {
            found.retain(|member| own(*member));
        }
    }

    /// C++ `ns::name`, `Type::member`, `ns::Type::member`: symbols whose qualified name ends with
    /// the written one.
    pub(super) fn cpp_qualified(&self, qualifier: &str, name: &str) -> Option<Ids> {
        let written = format!("{}.{name}", qualifier.replace("::", "."));
        let found: Ids = self
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&candidate| {
                let symbol = &self.symbols[candidate as usize];
                matches!(
                    self.file_type(symbol.file),
                    Some(FileType::Cpp | FileType::Ruby)
                ) && (symbol.parent != super::NONE
                    || self.file_type(symbol.file) != Some(FileType::Ruby))
                    && !self.is_local_class(symbol.parent)
                    && has_qualified_suffix(&symbol.qualified.replace("::", "."), &written)
            })
            .collect();
        (!found.is_empty()).then_some(found)
    }
}

/// The parameter types of a C++ function as comparable words, without the names of parameters,
/// default values and namespaces; nothing for a signature that was cut.
fn parameter_types(signature: &str, name: &str) -> Option<Vec<String>> {
    let open = signature
        .match_indices(name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].trim_start().starts_with('('))?;
    let list = signature[open..].trim_start().strip_prefix('(')?;
    let (mut depth, mut start, mut found) = (0_usize, 0, Vec::new());
    for (at, ch) in list.char_indices() {
        match ch {
            '(' | '<' | '[' | '{' => depth += 1,
            ')' if depth == 0 => {
                if !list[start..at].trim().is_empty() {
                    found.push(type_words(&list[start..at]));
                }
                return Some(found);
            }
            ')' | '>' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                found.push(type_words(&list[start..at]));
                start = at + 1;
            }
            '…' => return None,
            _ => {}
        }
    }
    None
}

/// `const Slice &` of `const leveldb::Slice& key = Slice()`.
fn type_words(parameter: &str) -> String {
    const PARTS: [&str; 14] = [
        "const", "volatile", "struct", "class", "enum", "unsigned", "signed", "int", "long",
        "short", "char", "bool", "float", "double",
    ];
    let text = parameter.split('=').next().unwrap_or(parameter);
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut words: Vec<&str> = Vec::new();
    let mut rest = text.trim();
    while let Some(first) = rest.chars().next() {
        let end = if is_word(first) {
            rest.find(|ch| !is_word(ch)).unwrap_or(rest.len())
        } else {
            first.len_utf8()
        };
        let (word, behind) = rest.split_at(end);
        rest = behind.trim_start();
        if let Some(inner) = rest.strip_prefix("::").filter(|_| is_word(first)) {
            rest = inner.trim_start();
        } else if word != ":" {
            words.push(word);
        }
    }
    // The last of two names is the one of the parameter: `Slice key`, `int count`, `Row* row`.
    let named = words.last().is_some_and(|last| {
        last.starts_with(is_word)
            && !PARTS.contains(last)
            && words[..words.len() - 1].iter().any(|word| {
                word.starts_with(is_word)
                    && !matches!(*word, "const" | "volatile" | "struct" | "class" | "enum")
            })
    });
    if named {
        words.pop();
    }
    words.join(" ")
}

/// File name without directory and extension: `src/db.c` and `include/db.h` pair as `db`.
fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.split('.').next().unwrap_or(name)
}
