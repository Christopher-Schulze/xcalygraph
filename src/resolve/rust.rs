//! Rust module paths, imports, inline modules, generic bounds and member lookup.

use super::Ids;
use super::*;
use crate::extract::engine::RUST_WRAPPERS;

/// The variable or path behind `(*x)` and `(&x)`; any other receiver stays as written.
pub(super) fn borrowed_place(receiver: &str) -> &str {
    receiver
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
        .map(|inner| inner.trim_start_matches(['*', '&']))
        .filter(|place| place.split('.').all(is_identifier))
        .unwrap_or(receiver)
}

/// Parsed tuple-struct pattern identity: `PATH#INDEX` plus the match scrutinee.
struct VariantPattern<'a> {
    enum_path: Option<&'a str>,
    variant: &'a str,
    index: i64,
    scrutinee: Option<&'a str>,
}

/// A module, and whether its re-exports or its plain `use` lines are asked for a name.
type UseLines = (u32, bool);

thread_local! {
    /// Where the `use` lines of modules lead, for the file in work.
    static USED_NAMES: std::cell::RefCell<known::Known<(UseLines, Name), Option<Target>>> =
        std::cell::RefCell::default();
}

/// Forgets what the previous file asked.
pub(super) fn start_file() {
    known::clear(&USED_NAMES);
}

/// Follows the `use` lines of a module to `name` once; modules can re-export each other.
fn remembered(
    lines: UseLines,
    name: &str,
    follow: impl FnOnce() -> Option<Target>,
) -> Option<Target> {
    let guarded = || DepthGuard::enter().and_then(|_guard| follow());
    known::remembered(&USED_NAMES, (lines, Name::new(name)), || None, guarded)
}

/// Whether the module `key` lies in the module `outer`.
fn rust_encloses(outer: &str, key: &str) -> bool {
    key.strip_prefix(outer)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::") || outer.ends_with("::"))
}

/// Whether a line lies in an item of the file: a function or an inline module.
fn inside_item(facts: &Facts, line: u32) -> bool {
    let mut symbols = facts.symbols.iter();
    symbols.any(|symbol| symbol.line <= line && line <= symbol.end_line)
}

/// Lines in which an import can supply a name, innermost scope first.
fn use_block(facts: &Facts, line: u32) -> (u32, u32) {
    facts
        .symbols
        .iter()
        .filter(|symbol| {
            (symbol.kind().is_callable() || symbol.kind() == SymKind::Mod)
                && symbol.line <= line
                && line <= symbol.end_line
        })
        .map(|symbol| (symbol.line, symbol.end_line))
        .max()
        .unwrap_or((0, u32::MAX))
}

/// `Builder::<Full>` as the path `Builder`; any other expression stays as written.
pub(super) fn without_type_arguments(qualifier: &str) -> Cow<'_, str> {
    if !qualifier.contains("::<") || qualifier.contains(['(', '.']) {
        return Cow::Borrowed(qualifier);
    }
    let mut path = String::with_capacity(qualifier.len());
    let mut depth = 0usize;
    let mut rest = qualifier;
    while let Some(ch) = rest.chars().next() {
        if depth == 0 && rest.starts_with("::<") {
            depth = 1;
            rest = &rest[3..];
            continue;
        }
        match ch {
            '<' if depth > 0 => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth == 0 => path.push(ch),
            _ => {}
        }
        rest = &rest[ch.len_utf8()..];
    }
    Cow::Owned(path)
}

thread_local! {
    /// Parameters behind `self` and whether there is one, by function.
    static COUNTS: std::cell::RefCell<super::known::Declared<Option<(usize, bool)>>> =
        std::cell::RefCell::default();
}

/// Line, type and first type argument of an `impl` header.
pub(super) type ImplHeader = (u32, Name, Option<Name>);

/// The header of `impl Shape for Row` or `impl<T> Shape for T`.
#[derive(PartialEq, Eq)]
pub(super) struct ImplTrait {
    pub line: u32,
    pub name: Name,
    pub owner: Name,
    pub borrows: usize,
    pub parameter: bool,
}

/// `Pin::new(&mut self.io).poll(cx)` runs the method of what is pinned.
#[cfg(feature = "lang-rust")]
pub(super) fn is_pinned(reference: &Ref) -> bool {
    let qualifier = reference.qualifier.as_deref();
    qualifier.is_some_and(|text| text.starts_with("Pin::new(") && text.ends_with(')'))
}

/// Split at the last `::`. Most names are short and unqualified, so avoid
/// preparing a substring search for every receiver and type.
pub(super) fn split_path(path: &str) -> Option<(&str, &str)> {
    let at = path.as_bytes().windows(2).rposition(|pair| pair == b"::")?;
    Some((&path[..at], &path[at + 2..]))
}

pub(super) fn path_name(path: &str) -> &str {
    split_path(path).map_or(path, |(_, name)| name)
}

/// The `impl` blocks of a file that implement a trait.
pub(super) fn impl_traits(references: &[Ref]) -> Vec<ImplTrait> {
    let mut found: Vec<ImplTrait> = references
        .iter()
        .filter(|known| known.kind == RefKind::Implement && known.scope.is_none())
        .map(|known| {
            // `impl fmt::Display for Row`
            let path = known.name.as_str();
            let path = path.split('<').next().unwrap_or(path);
            let name = path_name(path);
            // The type of `impl Shape for [u8]` has no name.
            let written = known.qualifier.as_deref().unwrap_or_default();
            let owner = written.trim_start_matches('&');
            ImplTrait {
                line: known.line,
                name: name.into(),
                owner: owner.into(),
                borrows: written.len() - owner.len(),
                parameter: false,
            }
        })
        .collect();
    found.sort_unstable_by_key(|block| block.line);
    found
}

/// Types named outside every item: the headers of `impl` blocks.
pub(super) fn impl_headers(references: &[Ref]) -> Vec<ImplHeader> {
    let types = |known: &&Ref| known.kind == RefKind::Type && known.scope.is_none();
    let mut headers = Vec::new();
    // References of one line are ordered by name: the argument is the next one in the source.
    for line in references.chunk_by(|left, right| left.line == right.line) {
        for owner in line.iter().filter(types) {
            let argument = line
                .iter()
                .filter(|next| next.byte > owner.byte)
                .min_by_key(|next| next.byte)
                .filter(types);
            headers.push((owner.line, owner.name, argument.map(|known| known.name)));
        }
    }
    headers
}

pub(super) enum ImplOwner {
    Direct,
    Shared,
}

impl<'a> Index<'a> {
    /// Rust impls can live outside the declaring module. Resolve the declared owner there
    /// before associating it with a same-name type from the crate-wide method table.
    pub(super) fn rust_impl_owner(&self, owner: u32, method: u32) -> Option<ImplOwner> {
        let candidate = &self.symbols[method as usize];
        let target = &self.symbols[owner as usize];
        if candidate.parent != NONE && self.symbols[candidate.parent as usize].kind.is_type() {
            return (candidate.parent == owner).then_some(ImplOwner::Direct);
        }
        let scope = method - self.base[candidate.file as usize];
        let facts = self.facts(candidate.file)?;
        let name = facts.symbols[scope as usize].owner.as_str();
        // A blanket impl does not belong to an unrelated type named like its parameter.
        if self.rust_owner_is_parameter(method, name) {
            return None;
        }
        if candidate.file == target.file
            && candidate.parent == target.parent
            && name == target.name.as_str()
        {
            return Some(ImplOwner::Direct);
        }
        // Nothing outside a function names a type declared in its body.
        let body = target.parent;
        if self
            .symbols
            .get(body as usize)
            .is_some_and(|symbol| symbol.kind.is_callable())
            && !std::iter::successors(Some(candidate.parent), |&parent| {
                self.symbols
                    .get(parent as usize)
                    .map(|symbol| symbol.parent)
            })
            .any(|parent| parent == body)
        {
            return None;
        }
        let _guard = DepthGuard::enter()?;
        let around = (candidate.parent != NONE)
            .then(|| candidate.parent - self.base[candidate.file as usize]);
        let (types, _) = self.resolve_type(candidate.file, None, around, name)?;
        if types.as_slice() == [owner] {
            return Some(ImplOwner::Direct);
        }
        // Alternative declarations in one module share its out-of-line
        // impls. Imports from distinct modules never establish that.
        let same_module = |&id: &u32| {
            let other = &self.symbols[id as usize];
            other.file == target.file
                && other.parent == target.parent
                && other.kind == target.kind
                && other.name == target.name
        };
        (types.contains(&owner) && types.iter().all(same_module)).then_some(ImplOwner::Shared)
    }

    pub(super) fn rust_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        start_file();
        for import in &facts.imports {
            let segments: Vec<&str> = import.spec.split("::").filter(|s| !s.is_empty()).collect();
            let Some(name) = import.names.first() else {
                // `extern crate name [as alias];` names a crate root.
                if let Some(module) = self.rust_crate_root(&import.spec) {
                    let local = import.alias.as_ref().unwrap_or(&import.spec);
                    imports.modules.push(module);
                    imports
                        .names
                        .insert(local.to_string(), Target::Module(module));
                }
                continue;
            };
            let base = if segments.is_empty() {
                self.rust_root_segment(file, name)
                    .map(|target| (target, true))
            } else {
                // An import inside `mod tests { .. }` counts `super` from that module.
                let depth = if segments[0] == "super" {
                    facts
                        .symbols
                        .iter()
                        .filter(|symbol| {
                            symbol.kind() == SymKind::Mod
                                && symbol.line < import.line
                                && import.line <= symbol.end_line
                        })
                        .count()
                } else {
                    0
                };
                self.rust_import_base(file, facts, import.line, depth, &segments)
                    .map(|target| (target, false))
            };
            let Some((base, is_leaf)) = base else {
                continue;
            };
            let target = if is_leaf {
                Some(base)
            } else if name == "*" {
                match base {
                    Target::Module(module) => {
                        imports.globs.push(module);
                        imports.modules.push(module);
                    }
                    Target::Symbols(_) => imports.rust_variants.push((import.line, base)),
                    Target::External(_) => {}
                }
                None
            } else {
                self.rust_member(file, &base, name)
            };
            let Some(target) = target else { continue };
            let local = import.alias.unwrap_or(*name);
            match &target {
                Target::Module(module) => imports.modules.push(*module),
                Target::External(external) => imports.externals.push(external.clone()),
                Target::Symbols(symbols) => {
                    if let Some(&symbol) = symbols.first() {
                        imports
                            .modules
                            .push(self.module_of(self.symbols[symbol as usize].file));
                    }
                }
            }
            if let Some(bound) = imports.names.get(local.as_str())
                && (*bound != target
                    || imports
                        .rust_names
                        .as_ref()
                        .is_some_and(|names| names.contains_key(local.as_str())))
            {
                let lines = imports
                    .rust_names
                    .get_or_insert_default()
                    .entry(local.to_string())
                    .or_default();
                if lines.is_empty() {
                    // Earlier scopes can bind the same alias to the same target.
                    lines.extend(
                        facts
                            .imports
                            .iter()
                            .take_while(|known| !std::ptr::eq(*known, import))
                            .filter(|known| {
                                known.alias.as_ref().or(known.names.first()) == Some(&local)
                            })
                            .map(|known| (known.line, bound.clone())),
                    );
                }
                lines.push((import.line, target.clone()));
            }
            imports.names.insert(local.to_string(), target);
        }
        // `use crate::parser::prelude::*` of `mod prelude { .. }` with its body in a file.
        let opened: Ids = imports
            .rust_variants
            .iter()
            .filter_map(|(_, base)| match base {
                Target::Symbols(found) if found.len() == 1 => Some(found[0]),
                _ => None,
            })
            .filter(|&id| self.symbols[id as usize].kind == SymKind::Mod)
            .collect();
        for module in opened {
            self.rust_inline_names(module, imports);
        }
        // `mod child;` declarations make child modules visible by name.
        let module = self.module_of(file);
        let key = self.modules.modules[module as usize].key.clone();
        for (symbol_index, symbol) in facts.symbols.iter().enumerate() {
            // Only `mod name;` declarations link file modules; an inline `mod name { .. }`
            // keeps its members in this file even when written on one line.
            if symbol.kind() == SymKind::Mod && symbol.flags & facts::FLAG_DECLARATION != 0 {
                imports.line = symbol.line;
                if let Some(reference) = self
                    .rust_path_refs
                    .get(&(file, symbol_index as u32))
                    .copied()
                {
                    if let Some(target) = self.modules.rust_path_target(file, reference)
                        && target != file
                    {
                        imports.file(target);
                    }
                    if symbol.parent.is_none()
                        && let Some(child) = self.modules.rust_path_module(file, reference)
                    {
                        imports
                            .names
                            .entry(symbol.name.to_string())
                            .or_insert(Target::Module(child));
                    }
                    continue;
                }
                if symbol.parent.is_some() {
                    continue;
                }
                let child = if self.rust_suite_roots.get(&file) == Some(&Some(file)) {
                    self.rust_declared_child(file, symbol_index as u32, &symbol.name)
                } else {
                    self.rust_child(&key, &symbol.name)
                };
                let Some(child) = child else {
                    continue;
                };
                imports
                    .names
                    .entry(symbol.name.to_string())
                    .or_insert(Target::Module(child));
                for &other in self.modules.files_of(child) {
                    imports.file(other);
                }
            }
        }
        self.rust_glob_names(file, &key, imports);
    }

    /// Resolve `use helpers::*; use counting::State;` in the declaring module, also when a
    /// child imports State through `super` or another module follows its re-export.
    fn rust_import_base(
        &self,
        file: u32,
        facts: &Facts,
        line: u32,
        depth: usize,
        segments: &[&str],
    ) -> Option<Target> {
        let direct = self.rust_path_within(file, depth, segments);
        if !matches!(direct, Some(Target::External(_)))
            || matches!(segments.first(), Some(&("crate" | "self" | "super")))
        {
            return direct;
        }
        let globs = facts
            .imports
            .iter()
            .filter(|import| import.names.first().is_some_and(|name| name == "*"));
        let mut candidates = globs.filter_map(|import| {
            let path: Vec<&str> = import.spec.split("::").filter(|s| !s.is_empty()).collect();
            let base = self.rust_path(file, &path)?;
            if !matches!(base, Target::Module(_)) {
                return None;
            }
            let found = segments
                .iter()
                .try_fold(base, |base, segment| self.rust_member(file, &base, segment));
            let found = found.filter(|target| !matches!(target, Target::External(_)))?;
            let (start, end) = use_block(facts, import.line);
            (start..=end).contains(&line).then_some(found)
        });
        // Different builds can open different modules. Never choose by import order.
        let Some(mut opened) = candidates.next() else {
            return direct;
        };
        for other in candidates {
            if other == opened {
                continue;
            }
            match (&mut opened, other) {
                (Target::Symbols(ids), Target::Symbols(more)) => ids.extend(more),
                _ => return direct,
            }
        }
        if let Target::Symbols(ids) = &mut opened {
            ids.sort_unstable();
            ids.dedup();
        }
        Some(opened)
    }

    /// What a glob brings in of a module that is written with its body: items and re-exports.
    fn rust_inline_names(&self, module: u32, imports: &mut Imports) {
        let block = &self.symbols[module as usize];
        let Some(facts) = self.facts(block.file) else {
            return;
        };
        let base = self.base[block.file as usize];
        for (index, symbol) in facts.symbols.iter().enumerate() {
            if symbol.parent == Some(module - base) {
                let found = Target::Symbols(smallvec::smallvec![base + index as u32]);
                let names = &mut imports.names;
                names.entry(symbol.name.to_string()).or_insert(found);
            }
        }
        for import in facts.imports.iter().filter(|import| {
            import.reexport && (block.line..=block.end_line).contains(&import.line)
        }) {
            let Some(local) = import.alias.as_ref().or(import.names.first()) else {
                continue;
            };
            if local != "*"
                && !imports.names.contains_key(local.as_str())
                && let Some(target) = self.rust_inline_reexport(module, local)
            {
                imports.names.insert(local.to_string(), target);
            }
        }
    }

    /// Names a glob brings in besides the items of its module: re-exports, and for an enclosing
    /// module (`use super::*`) its private imports and child modules, too.
    fn rust_glob_names(&self, file: u32, key: &str, imports: &mut Imports) {
        let mut at = 0;
        while let Some(&module) = imports.globs.get(at) {
            at += 1;
            let glob_key = self.modules.modules[module as usize].key.as_str();
            let encloses = rust_encloses(glob_key, key);
            for &source in self.modules.files_of(module) {
                let Some(facts) = self.facts(source).filter(|_| source != file) else {
                    continue;
                };
                for import in facts.imports.iter().filter(|import| {
                    (encloses || import.reexport) && !inside_item(facts, import.line)
                }) {
                    let segments: Vec<&str> =
                        import.spec.split("::").filter(|s| !s.is_empty()).collect();
                    let Some(name) = import.names.first() else {
                        continue;
                    };
                    let local = import.alias.as_ref().unwrap_or(name);
                    if imports.names.contains_key(local.as_str()) {
                        continue;
                    }
                    let target = if segments.is_empty() {
                        self.rust_root_segment(source, name)
                    } else {
                        self.rust_import_base(source, facts, import.line, 0, &segments)
                            .and_then(|base| match (&base, name.as_str()) {
                                (Target::Module(module), "*") => {
                                    if !imports.globs.contains(module) {
                                        imports.globs.push(*module);
                                    }
                                    None
                                }
                                (Target::Symbols(_), "*") => {
                                    let variants = (0, base);
                                    if !imports.rust_variants.contains(&variants) {
                                        imports.rust_variants.push(variants);
                                    }
                                    None
                                }
                                (_, "*") => None,
                                _ => self.rust_member(source, &base, name),
                            })
                    };
                    if let Some(target) = target {
                        imports.names.insert(local.to_string(), target);
                    }
                }
                for symbol in facts.symbols.iter().filter(|symbol| {
                    encloses
                        && symbol.parent.is_none()
                        && symbol.kind() == SymKind::Mod
                        && symbol.flags & facts::FLAG_DECLARATION != 0
                }) {
                    if let Some(child) = self.rust_child(glob_key, &symbol.name) {
                        imports
                            .names
                            .entry(symbol.name.to_string())
                            .or_insert(Target::Module(child));
                    }
                }
            }
        }
    }

    /// The imports as the reference sees them, when its first name is bound by several `use`
    /// lines: the innermost function or module around both the line and the reference decides.
    pub(super) fn rust_visible_imports(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Imports> {
        let bound = imports.rust_names.as_ref()?;
        let path = reference
            .qualifier
            .as_deref()
            .unwrap_or(reference.name.as_str());
        let path = path
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)
            .unwrap_or(path);
        let head = path.split([':', '.', ',', '(', '?']).next()?;
        let lines = bound.get(head)?;
        let target = self.rust_use_at(file, lines, reference.line).cloned();
        let mut visible = imports.clone();
        match target {
            Some(target) => visible.names.insert(head.to_owned(), target),
            None => visible.names.remove(head),
        };
        Some(visible)
    }

    pub(super) fn rust_use_at<'b>(
        &self,
        file: u32,
        lines: &'b [RustUseLine],
        line: u32,
    ) -> Option<&'b Target> {
        let facts = self.facts(file)?;
        lines
            .iter()
            .map(|(site, target)| (use_block(facts, *site), target))
            .filter(|((start, end), _)| (*start..=*end).contains(&line))
            .max_by_key(|(range, _)| *range)
            .map(|(_, target)| target)
    }

    /// Variant `name` of an enum that a glob opens around `line`.
    pub(super) fn rust_glob_variant(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
        line: u32,
    ) -> Option<u32> {
        imports.rust_variants.iter().find_map(|glob| {
            let Some(Target::Symbols(owners)) =
                self.rust_use_at(file, std::slice::from_ref(glob), line)
            else {
                return None;
            };
            self.by_name.get(name)?.iter().copied().find(|&variant| {
                let symbol = &self.symbols[variant as usize];
                symbol.kind == SymKind::Const && owners.contains(&symbol.parent)
            })
        })
    }

    /// Whether a method of `impl<M: Matcher> Trait for &M` in `file` shows that the parameter `M`
    /// stands for types with a trait of the project only.
    pub(super) fn rust_bounded_by_project(
        &self,
        file: u32,
        imports: &Imports,
        parameter: &str,
    ) -> bool {
        self.facts(file).is_some_and(|facts| {
            facts.symbols.iter().enumerate().any(|(local, symbol)| {
                *symbol.owner == *parameter
                    && self
                        .rust_generic_bound_types(file, imports, Some(local as u32), parameter)
                        .is_some_and(|traits| !traits.is_empty())
            })
        })
    }

    /// Method `name` that a trait of the project adds to a type of another crate. Only a trait in
    /// scope can add one; `receiver` is the written type of the value, when known.
    pub(super) fn rust_extension(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
        receiver: Option<&str>,
    ) -> Option<u32> {
        let written = receiver.map(|text| {
            let text = text.strip_prefix(facts::FULL_TYPE_PREFIX).unwrap_or(text);
            crate::extract::engine::type_name(super::rust_values::pointee(text))
        });
        // The name alone decides only where no standard type is likely to have it.
        let by_name = !super::is_common_member(name);
        if !by_name && written.is_none() {
            return None;
        }
        let known = self.by_name.get(name)?;
        let declared: Ids = known
            .iter()
            .copied()
            .filter(|&member| {
                let parent = self.symbols[member as usize].parent;
                parent != NONE
                    && self.symbols[parent as usize].kind == SymKind::Trait
                    && self.rust_trait_in_scope(file, imports, parent)
            })
            .collect();
        if declared.is_empty() {
            return None;
        }
        let on_foreign_type = |&member: &u32| {
            let symbol = &self.symbols[member as usize];
            symbol.kind == SymKind::Method
                && self.file_type(symbol.file) == Some(FileType::Rust)
                && (symbol.parent == NONE || !self.symbols[symbol.parent as usize].kind.is_type())
                && self.rust_owner(member).is_some_and(|owner| {
                    // `impl<M: Matcher> Matcher for &M` covers what satisfies the bound only.
                    let parameter = self.rust_owner_is_parameter(member, owner);
                    let declared = self.by_name.get(owner).is_some_and(|named| {
                        named
                            .iter()
                            .any(|&known| self.symbols[known as usize].kind.is_type())
                    });
                    !parameter && !declared
                })
        };
        let mut foreign: Ids = known.iter().copied().filter(on_foreign_type).collect();
        if foreign.is_empty()
            && let &[method] = declared.as_slice()
        {
            // Without an `impl` of its own the method is a default one.
            let owner = self.symbols[method as usize].parent;
            if self.rust_extension_traits.contains(&owner) {
                foreign.push(method);
            }
        }
        let mut matching = foreign
            .iter()
            .copied()
            .filter(|&member| written.is_some() && self.rust_owner(member) == written.as_deref());
        match (matching.next(), matching.next()) {
            (Some(only), None) => Some(only),
            (None, _) if by_name => match foreign.as_slice() {
                &[only] => Some(only),
                _ => None,
            },
            _ => None,
        }
    }

    /// The method of `impl Builder<WithBody>` for `Builder::<WithBody>::new(..)` when another
    /// `impl` of the type has the same name for a different argument.
    pub(super) fn rust_impl_by_argument(&self, qualifier: &str, methods: &[u32]) -> Option<u32> {
        let (_, arguments) = qualifier.split_once("::<")?;
        let wanted = crate::extract::engine::type_name(arguments.strip_suffix('>')?);
        self.rust_applied_member(methods, &wanted)
    }

    /// The one of `methods` whose `impl` block names `argument` for the type.
    pub(super) fn rust_applied_member(&self, methods: &[u32], argument: &str) -> Option<u32> {
        let mut matching = methods.iter().copied().filter(|&method| {
            let symbol = &self.symbols[method as usize];
            self.rust_impl_arguments
                .get(&symbol.file)
                .zip(self.rust_owner(method))
                .and_then(|(headers, owner)| {
                    let before = headers.partition_point(|(line, ..)| *line <= symbol.line);
                    headers[..before]
                        .iter()
                        .rev()
                        .find(|(_, known, _)| known.as_str() == owner)
                })
                .and_then(|(.., known)| known.as_ref())
                .is_some_and(|known| known.as_str() == argument)
        });
        matching.next().filter(|_| matching.next().is_none())
    }

    /// The trait whose `impl` block holds a method; none for one of the type itself.
    pub(super) fn rust_trait_of(&self, method: u32) -> Option<&str> {
        Some(self.rust_trait_block(method)?.name.as_str())
    }

    /// The type of a list in `impl Shape for [Row]`, whose methods have no owner.
    #[cfg(feature = "lang-rust")]
    pub(super) fn rust_list_owner(&self, method: u32) -> Option<&str> {
        let owner = &self.rust_trait_block(method)?.owner;
        owner.starts_with('[').then_some(owner.as_str())
    }

    /// An impl header has no symbol scope. Of names repeated in inline modules, use the
    /// innermost declaration visible at the header, never one in a sibling module.
    pub(super) fn rust_impl_type(
        &self,
        file: u32,
        imports: &Imports,
        header: &Ref,
        name: &str,
    ) -> Option<(Ids, Confidence)> {
        let (mut types, confidence) = self.resolve_type(file, Some(imports), header.scope, name)?;
        if types.len() > 1 && header.scope.is_none() && !name.contains("::") {
            let parent_line = |&id: &u32| {
                let symbol = &self.symbols[id as usize];
                let Some(parent) = self.symbols.get(symbol.parent as usize) else {
                    return Some(0);
                };
                if parent.file != file || parent.kind != SymKind::Mod {
                    return Some(0);
                }
                (parent.line..=parent.end_line)
                    .contains(&header.line)
                    .then_some(parent.line)
            };
            let nearest = types.iter().filter_map(parent_line).max()?;
            types.retain(|id| parent_line(id) == Some(nearest));
        }
        Some((types, confidence))
    }

    pub(super) fn rust_blanket_impl(&self, file: u32, header: &Ref) -> bool {
        let Some(blocks) = self.rust_impl_traits.get(&file) else {
            return false;
        };
        let at = blocks.partition_point(|block| block.line < header.line);
        blocks.get(at).is_some_and(|block| {
            block.line == header.line
                && block.parameter
                && header
                    .qualifier
                    .as_deref()
                    .is_some_and(|name| name.trim_start_matches('&') == block.owner.as_str())
        })
    }

    pub(super) fn rust_owner_is_parameter(&self, method: u32, owner: &str) -> bool {
        let file = self.symbols[method as usize].file;
        let scope = method - self.base[file as usize];
        self.rust_generic_parameters
            .get(&(file, scope))
            .is_some_and(|names| names.iter().any(|name| **name == *owner))
    }

    pub(super) fn rust_trait_block(&self, method: u32) -> Option<&ImplTrait> {
        let symbol = &self.symbols[method as usize];
        let owner = self.rust_owner(method)?;
        if owner.is_empty() && symbol.kind != SymKind::Method {
            return None;
        }
        let traits = self.rust_impl_traits.get(&symbol.file)?;
        let behind = traits.partition_point(|block| block.line <= symbol.line);
        let block = traits[..behind].last()?;
        let known = &block.owner;
        // `impl Flat { .. }` behind `impl Shape for Row {}`.
        if !owner.is_empty()
            && !known.is_empty()
            && owner != known.as_str()
            && path_name(owner) != path_name(known)
        {
            return None;
        }
        // Another `impl` starts between the trait and the method: `impl Row {`.
        let headers = self.rust_impl_arguments.get(&symbol.file)?;
        let from = headers.partition_point(|(known, ..)| *known < block.line);
        let mut lines = headers[from..]
            .iter()
            .take_while(|(known, ..)| *known <= symbol.line)
            .filter(|(_, known, _)| known.as_str() == owner)
            .map(|(line, ..)| *line);
        // `impl From<&Row> for Row` names the type twice on its line.
        let first = lines.next();
        // A type parameter cannot have an inherent impl. In `impl<T> Ext for T`
        // a second `T` in `where T: Read` still belongs to the same header.
        (lines.all(|line| Some(line) == first)
            || block.parameter && self.rust_owner_is_parameter(method, owner))
        .then_some(block)
    }

    /// Method `name` of these traits with those of their implementations, unless they are many.
    #[cfg(feature = "lang-rust")]
    pub(super) fn rust_dispatched(
        &self,
        traits: &[u32],
        name: &str,
        test: bool,
    ) -> Option<Outcome> {
        let mut found: Ids = traits
            .iter()
            .flat_map(|&bound| self.members(bound, name))
            .collect();
        if found.is_empty() {
            return None;
        }
        let implementing: Ids = traits
            .iter()
            .flat_map(|&bound| self.rust_implementing(bound, name))
            .filter(|&method| test || !self.is_test(method))
            .collect();
        if implementing.len() <= super::MAX_DISPATCH {
            found.extend(implementing);
        }
        found.sort_unstable();
        found.dedup();
        let targets = found.iter().map(|&id| (id, Confidence::Inferred)).collect();
        Some(Outcome::Targets(targets, Confidence::Inferred))
    }

    /// The methods `name` of the `impl` blocks of a trait, those for types of the language and of
    /// other crates included.
    pub(super) fn rust_implementing(&self, bound: u32, name: &str) -> impl Iterator<Item = u32> {
        let wanted = self.symbols[bound as usize].name;
        let known = self.by_name.get(name).into_iter().flatten().copied();
        known.filter(move |&method| {
            self.symbols[method as usize].kind.is_callable()
                && self.rust_trait_of(method) == Some(wanted.as_str())
        })
    }

    /// `self.get_mut()` with `self: Pin<&mut Self>`: the method of the pointer.
    pub(super) fn rust_of_pin(&self, file: u32, reference: &Ref) -> bool {
        matches!(
            reference.name.as_str(),
            "get_mut" | "get_ref" | "get_unchecked_mut" | "as_mut" | "as_ref" | "set"
        ) && reference.qualifier.as_deref() == Some("self")
            && self.rust_pinned_self(file, reference.scope)
    }

    fn rust_pinned_self(&self, file: u32, scope: Option<u32>) -> bool {
        scope.is_some_and(|scope| {
            let header = self.header(self.base[file as usize] + scope);
            header.contains("self: Pin<") || header.contains("self: std::pin::Pin<")
        })
    }

    /// Generated pin projections expose the fields of the pinned struct. They
    /// do not expose its methods. A project-defined method has its own result.
    pub(super) fn rust_projected_fields(&self, file: u32, binding: &Binding) -> Option<Ids> {
        let chain = binding
            .type_name
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)?;
        let method = match chain {
            "self,project()" | "self,as_mut(),project()" => "project",
            "self,project_ref()" | "self,as_ref(),project_ref()" => "project_ref",
            _ => return None,
        };
        if !self.rust_pinned_self(file, binding.scope) {
            return None;
        }
        let types = self.owner_type(file, binding.scope)?;
        let &[owner] = types.as_slice() else {
            return None;
        };
        (self.symbols[owner as usize].flags & facts::FLAG_RUST_PIN_PROJECT != 0
            && self.members(owner, method).is_empty())
        .then_some(types)
    }

    /// Whether a file has `impl TRAIT for OWNER`.
    #[cfg(feature = "lang-rust")]
    pub(super) fn rust_implements(&self, name: &str, owner: &str) -> bool {
        self.rust_implemented.contains(&(name.into(), owner.into()))
    }

    /// A method that the type has itself is called before one of the same name that a trait gives.
    pub(super) fn rust_prefer_inherent(&self, methods: &mut Ids) {
        let own = |&method: &u32| {
            let symbol = &self.symbols[method as usize];
            symbol.kind.is_callable()
                && self
                    .rust_owner(method)
                    .is_some_and(|owner| !owner.is_empty())
                && self.rust_trait_of(method).is_none()
                && (symbol.parent == NONE
                    || self.symbols[symbol.parent as usize].kind != SymKind::Trait)
        };
        let count = |method: u32| self.rust_parameter_count(method).map(|(count, _)| count);
        let Some(first) = methods.iter().copied().find(|method| own(method)) else {
            return;
        };
        // `fmt(&mut self)` of the type beside `fmt(&self, f)` of `Display`: the call tells.
        methods.retain(|&mut method| own(&method) || count(method) != count(first));
    }

    /// `#[cfg(unix)] pub use unix::*;`: the build chooses between functions of one name.
    pub(super) fn rust_build_variants(&self, found: &[u32]) -> bool {
        found.len() > 1
            && found.iter().all(|&id| {
                let symbol = &self.symbols[id as usize];
                symbol.kind == SymKind::Fn
                    && self.file_type(symbol.file) == Some(FileType::Rust)
                    && self.owner_name(id).is_empty()
            })
    }

    pub(super) fn rust_parameter_count(&self, symbol: u32) -> Option<(usize, bool)> {
        super::known::declared(&COUNTS, self.generation, symbol, || {
            #[cfg(feature = "lang-rust")]
            let count = super::rust_text::parameter_count(self.header(symbol));
            #[cfg(not(feature = "lang-rust"))]
            let count = None;
            count
        })
    }

    /// Whether a call can hand its arguments to a function: Rust has none that are left out. The
    /// object of `Shape::area(&row)` counts, the one of `row.area()` does not.
    pub(super) fn rust_takes(&self, target: u32, arity: u8) -> bool {
        if arity == facts::NO_ARITY || arity == facts::RUST_OPERATOR {
            return true;
        }
        let Some(symbol) = self.symbols.get(target as usize) else {
            return true;
        };
        if !symbol.kind.is_callable() || self.file_type(symbol.file) != Some(FileType::Rust) {
            return true;
        }
        let Some((count, with_self)) = self.rust_parameter_count(target) else {
            return true;
        };
        let given = usize::from(arity);
        given == count || with_self && given == count + 1
    }

    /// A private trait declared beside its impl cannot add a method in a sibling module.
    pub(super) fn rust_hidden_method(&self, file: u32, method: u32) -> bool {
        let Some(symbol) = self.symbols.get(method as usize) else {
            return false;
        };
        if symbol.file == file || symbol.kind != SymKind::Method {
            return false;
        }
        let local = |id: u32| {
            let bound = &self.symbols[id as usize];
            bound.kind == SymKind::Trait
                && bound.parent == NONE
                && bound.signature.starts_with("trait ")
                // A descendant can call through a trait object without importing its trait.
                && !rust_encloses(
                    &self.modules.modules[self.module_of(bound.file) as usize].key,
                    &self.modules.modules[self.module_of(file) as usize].key,
                )
        };
        if symbol.parent != NONE && self.symbols[symbol.parent as usize].kind == SymKind::Trait {
            return local(symbol.parent);
        }
        let Some(name) = self.rust_trait_of(method) else {
            return false;
        };
        self.by_module
            .get(&(self.module_of(symbol.file), name))
            .is_some_and(|ids| matches!(ids.as_slice(), &[id] if local(id)))
    }

    /// A derived trait can supply the method being delegated to a field. An
    /// explicit impl of another trait with the same method name is no proof.
    pub(super) fn rust_derived_instead(&self, method: u32, bound: &str) -> bool {
        if self
            .symbols
            .get(method as usize)
            .is_none_or(|symbol| symbol.kind != SymKind::Method)
            || self
                .rust_trait_of(method)
                .is_none_or(|other| other == bound)
            // A project trait and a derive macro can have the same name.
            || self.by_name.get(bound).is_some_and(|ids| {
                ids.iter().any(|&id| self.symbols[id as usize].kind == SymKind::Trait)
            })
            // A by-value method wins before auto-borrow for a derived method.
            || !self.header(method).split_once('(').is_some_and(|(_, rest)| {
                rest.split([',', ')']).next().is_some_and(|first| first.trim() == "&self")
            })
        {
            return false;
        }
        self.rust_owner_of(method).is_some_and(|owners| {
            !owners.is_empty()
                && owners.iter().all(|&owner| {
                    let file = self.symbols[owner as usize].file;
                    let local = owner - self.base[file as usize];
                    self.surface(file)
                        .and_then(|surface| {
                            surface.source_identity(SourceIdentityKind::RustDerives, local)
                        })
                        .is_some_and(|names| {
                            names.split_ascii_whitespace().any(|name| name == bound)
                        })
                })
        })
    }

    /// A bare call constructs a tuple struct or an enum variant, never the enum itself.
    pub(super) fn rust_has_no_constructor(&self, symbol: u32) -> bool {
        let record = &self.symbols[symbol as usize];
        let local = symbol - self.base[record.file as usize];
        record.kind == SymKind::Enum
            || record.kind == SymKind::Struct
                && self.rust_named_fields.contains(&(record.file, local))
    }

    /// What a `use` line inside of a function around `reference` brings under its name: the
    /// function can have that name itself.
    pub(super) fn rust_used_inside(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Ids> {
        let name = reference.name.as_str();
        let Some(Target::Symbols(symbols)) = imports.names.get(name) else {
            return None;
        };
        let facts = self.facts(file)?;
        let mut lines = facts
            .imports
            .iter()
            .filter(|import| import.alias.or(import.names.first().copied()) == Some(reference.name))
            .map(|import| import.line)
            .peekable();
        lines.peek()?;
        let functions: smallvec::SmallVec<[(u32, u32); 4]> = scope_chain(facts, reference.scope)
            .map(|local| &facts.symbols[local as usize])
            .filter(|symbol| symbol.kind().is_callable())
            .map(|symbol| (symbol.line, symbol.end_line))
            .collect();
        lines
            .any(|line| {
                functions
                    .iter()
                    .any(|(start, end)| *start <= line && line <= *end)
            })
            .then(|| symbols.clone())
    }

    /// `use self::Frame::*;` inside of a function around `reference`: it hides what the file
    /// imports by name.
    pub(super) fn rust_opened_inside(&self, file: u32, imports: &Imports, reference: &Ref) -> bool {
        self.facts(file).is_some_and(|facts| {
            scope_chain(facts, reference.scope).any(|local| {
                let symbol = &facts.symbols[local as usize];
                symbol.kind().is_callable()
                    && imports
                        .rust_variants
                        .iter()
                        .any(|(line, _)| symbol.line <= *line && *line <= symbol.end_line)
            })
        })
    }

    /// The function that has the name of a module which an import or `mod` line names.
    pub(super) fn rust_function_beside(&self, file: u32, name: &str) -> Option<Ids> {
        let symbols = |target| match target {
            Some(Target::Symbols(symbols)) => Some(symbols),
            _ => None,
        };
        let facts = self.facts(file)?;
        let imported = facts
            .imports
            .iter()
            .filter(|import| {
                import
                    .alias
                    .as_ref()
                    .or(import.names.first())
                    .map(Name::as_str)
                    == Some(name)
            })
            .find_map(|import| {
                let segments: Vec<&str> =
                    import.spec.split("::").filter(|s| !s.is_empty()).collect();
                let base = self.rust_import_base(file, facts, import.line, 0, &segments)?;
                symbols(self.rust_value_member(file, &base, import.names.first()?))
            });
        imported.or_else(|| {
            let own = Target::Module(self.module_of(file));
            symbols(self.rust_value_member(file, &own, name))
        })
    }

    /// The first type argument in the header of the `impl` around a method.
    #[cfg(feature = "lang-rust")]
    pub(super) fn rust_impl_argument(&self, method: u32) -> Option<&str> {
        let symbol = &self.symbols[method as usize];
        let owner = self.rust_owner(method)?;
        let headers = self.rust_impl_arguments.get(&symbol.file)?;
        let before = headers.partition_point(|(line, ..)| *line <= symbol.line);
        let (.., argument) = headers[..before]
            .iter()
            .rev()
            .find(|(_, known, _)| known.as_str() == owner)?;
        argument.as_ref().map(Name::as_str)
    }

    /// Name of the type whose `impl` block holds a method.
    pub(super) fn rust_owner(&self, member: u32) -> Option<&str> {
        let file = self.symbols[member as usize].file;
        let symbol = &self.facts(file)?.symbols[(member - self.base[file as usize]) as usize];
        Some(symbol.owner.as_str())
    }

    pub(super) fn rust_trait_in_scope(&self, file: u32, imports: &Imports, symbol: u32) -> bool {
        let module = self.module_of(self.symbols[symbol as usize].file);
        let named = |target: &Target| matches!(target, Target::Symbols(s) if s.contains(&symbol));
        module == self.module_of(file)
            || imports.globs.contains(&module)
            || imports.names.values().any(named)
            || imports
                .rust_names
                .iter()
                .any(|names| names.values().flatten().any(|(_, target)| named(target)))
    }

    /// `impl Transport for Box<dyn Transport>` answers a call on a written `Box<dyn Transport>`
    /// before the trait object inside does.
    pub(super) fn rust_pointer_method(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        chain: &[&str],
        name: &str,
    ) -> Option<(u32, Confidence)> {
        let scope = self.scope_ids[self.module_of(file) as usize];
        let methods = |pointer: &str| {
            let pointer = RUST_WRAPPERS.iter().find(|known| **known == pointer)?;
            self.methods.get(&(scope, *pointer, name))
        };
        if RUST_WRAPPERS
            .iter()
            .all(|pointer| methods(pointer).is_none())
        {
            return None;
        }
        let (last, owners) = chain.split_last()?;
        let (text, site, inner) = if owners.is_empty() {
            let binding =
                self.binding(file, reference.scope, last, reference.line, reference.byte)?;
            (binding.type_name.as_str(), file, reference.scope)
        } else {
            let Receiver::Known(types, _) = self.receiver_type(file, imports, reference, owners)
            else {
                return None;
            };
            let (owner, text) = types
                .iter()
                .find_map(|&owner| Some((owner, *self.field_types.get(&(owner, *last))?)))?;
            let site = self.symbols[owner as usize].file;
            (text, site, Some(owner - self.base[site as usize]))
        };
        let text = text.strip_prefix(facts::FULL_TYPE_PREFIX).unwrap_or(text);
        let (pointer, _) = text.split_once('<')?;
        let &[method] = methods(path_name(pointer))?.as_slice() else {
            return None;
        };
        let (types, _) = self.resolve_type(
            site,
            None,
            inner,
            &crate::extract::engine::type_name(super::rust_values::pointee(text)),
        )?;
        let declaring = |&&member: &&u32| {
            let parent = self.symbols[member as usize].parent;
            parent != NONE && self.symbols[parent as usize].kind == SymKind::Trait
        };
        let mut declarations = self.by_name.get(name)?.iter().filter(declaring);
        let declared = types
            .iter()
            .any(|&object| !self.members_direct(object, name).is_empty())
            && types
                .iter()
                .all(|&object| self.symbols[object as usize].kind == SymKind::Trait);
        declared.then(|| {
            let only = declarations.next().is_some() && declarations.next().is_none();
            let confidence = if only {
                Confidence::Exact
            } else {
                Confidence::Inferred
            };
            (method, confidence)
        })
    }

    /// `(**self).name()` in `impl<T: Trait> Trait for Box<T>`: the method of the bound.
    pub(super) fn rust_wrapped_self(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        name: &str,
    ) -> Option<Ids> {
        let index = self.base[file as usize] + scope?;
        if !self
            .rust_owner(index)
            .is_some_and(|owner| RUST_WRAPPERS.contains(&owner))
        {
            return None;
        }
        let mut found: Ids = self
            .rust_generic_parameters
            .get(&(file, scope?))?
            .iter()
            .filter_map(|parameter| self.rust_generic_bound_types(file, imports, scope, parameter))
            .flatten()
            .flat_map(|bound| self.members_direct(bound, name))
            .collect();
        found.sort_unstable();
        found.dedup();
        (found.len() == 1).then_some(found)
    }

    /// The inline module around `scope` when no glob opens it to the items around it: a bare name
    /// there is its own item, an import or no item of the root.
    pub(super) fn rust_closed_module(&self, file: u32, scope: Option<u32>) -> Option<u32> {
        let facts = self.facts(file)?;
        let local = scope_chain(facts, scope)
            .find(|&local| facts.symbols[local as usize].kind() == SymKind::Mod)?;
        let module = &facts.symbols[local as usize];
        let open = facts.imports.iter().any(|import| {
            (module.line..=module.end_line).contains(&import.line)
                && self.rust_glob_is_external(file, import) == Some(false)
        });
        (!open).then(|| self.base[file as usize] + local)
    }

    /// Whether a glob import leaves the root; `None` for any other import.
    fn rust_glob_is_external(&self, file: u32, import: &facts::Import) -> Option<bool> {
        if import.names.first()? != "*" {
            return None;
        }
        let segments: smallvec::SmallVec<[&str; 8]> =
            import.spec.split("::").filter(|s| !s.is_empty()).collect();
        Some(
            !matches!(segments.first(), Some(&("crate" | "self" | "super")))
                && matches!(self.rust_path(file, &segments), Some(Target::External(_))),
        )
    }

    /// Whether a function around `scope`, at most `levels` symbols up, imports an external glob:
    /// its names win over those of the items around the function.
    pub(super) fn rust_glob_may_hide(&self, file: u32, scope: Option<u32>, levels: usize) -> bool {
        let Some(facts) = self.facts(file) else {
            return false;
        };
        scope_chain(facts, scope).take(levels).any(|local| {
            let symbol = &facts.symbols[local as usize];
            symbol.kind().is_callable()
                && facts.imports.iter().any(|import| {
                    (symbol.line..=symbol.end_line).contains(&import.line)
                        && self.rust_glob_is_external(file, import) == Some(true)
                })
        })
    }

    /// The inline module declaring an item in this file, if any.
    pub(super) fn rust_item_module(&self, file: u32, symbol: u32) -> Option<u32> {
        let item = &self.symbols[symbol as usize];
        (item.file == file
            && item.parent != NONE
            && self.symbols[item.parent as usize].kind == SymKind::Mod)
            .then_some(item.parent)
    }

    /// Whether `symbol` is declared below `outer`.
    pub(super) fn declared_inside(&self, symbol: u32, outer: u32) -> bool {
        std::iter::successors(Some(symbol), |&current| {
            Some(self.symbols[current as usize].parent).filter(|&parent| parent != NONE)
        })
        .any(|current| current == outer)
    }

    /// Whether a type is an alias for a standard result of its first parameter
    /// (`type Result<T> = std::result::Result<T, Error>`).
    fn rust_wraps_parameter(&self, symbol: u32) -> bool {
        let symbol = &self.symbols[symbol as usize];
        let written = symbol.signature.as_str();
        symbol.kind == SymKind::Alias
            && written.split_once(" = ").is_some_and(|(declared, target)| {
                let parameter = declared
                    .split_once('<')
                    .and_then(|(_, rest)| rest.split([',', '>', ':', ' ']).next());
                parameter.is_some() && rust_values::wrapped(target) == parameter
            })
    }

    /// Inline modules of `file` around the symbol `scope`.
    pub(super) fn rust_inline_depth(&self, file: u32, scope: Option<u32>) -> usize {
        self.facts(file).map_or(0, |facts| {
            scope_chain(facts, scope)
                .filter(|&local| facts.symbols[local as usize].kind() == SymKind::Mod)
                .count()
        })
    }

    /// `rust_path` from inside `depth` inline modules: each of them takes one leading `super`.
    pub(super) fn rust_path_within(
        &self,
        file: u32,
        depth: usize,
        segments: &[&str],
    ) -> Option<Target> {
        let supers = segments
            .iter()
            .take(depth)
            .take_while(|segment| **segment == "super")
            .count();
        if supers == 0 || supers < depth {
            return self.rust_path(file, segments);
        }
        let mut path: smallvec::SmallVec<[&str; 8]> = smallvec::smallvec!["self"];
        path.extend_from_slice(&segments[supers..]);
        self.rust_path(
            file,
            if path.get(1) == Some(&"super") {
                &path[1..]
            } else {
                &path
            },
        )
    }

    pub(super) fn rust_scoped_path(
        &self,
        file: u32,
        scope: Option<u32>,
        segments: &[&str],
    ) -> Option<Target> {
        let depth = if segments.first() == Some(&"super") {
            self.rust_inline_depth(file, scope)
        } else {
            0
        };
        let target = self.rust_path_within(file, depth, segments);
        // `use crate::client::conn;` makes `conn::http1` a path of the project.
        if matches!(target, Some(Target::External(_)))
            && let Some(first) = self
                .file_imports
                .get(file as usize)
                .and_then(|imports| imports.names.get(*segments.first()?))
                .filter(|first| !matches!(first, Target::External(_)))
        {
            return segments[1..]
                .iter()
                .try_fold(first.clone(), |base, segment| {
                    self.rust_member(file, &base, segment)
                });
        }
        target
    }

    /// A sibling of an explicit suite can also be a target in its own right.
    /// Keep only unambiguous declarations and never route conflicts to the library.
    pub(super) fn rust_suite_roots(&self) -> HashMap<u32, Option<u32>> {
        let mut roots = HashMap::default();
        for path in self.modules.rust_targets() {
            if !matches!(
                modules::parent_dir(path).rsplit('/').next(),
                Some("tests" | "benches" | "examples")
            ) {
                continue;
            }
            let Some(&root) = self.path_index.get(path) else {
                continue;
            };
            let Some(facts) = self.surface(root) else {
                continue;
            };
            let mut register = |file| {
                let owner = roots.entry(file).or_insert(Some(root));
                if *owner != Some(root) {
                    *owner = None;
                }
            };
            register(root);
            for (index, item) in facts.symbols.iter().enumerate() {
                if item.parent.is_none()
                    && item.kind() == SymKind::Mod
                    && item.flags & FLAG_DECLARATION != 0
                    && let Some(module) = self.rust_declared_child(root, index as u32, &item.name)
                    && let &[file] = self.modules.files_of(module)
                {
                    register(file);
                }
            }
        }
        roots
    }

    fn rust_declared_child(&self, root: u32, index: u32, name: &str) -> Option<u32> {
        if let Some(&reference) = self.rust_path_refs.get(&(root, index)) {
            return self.modules.rust_path_module(root, reference);
        }
        let directory = modules::parent_dir(&self.input.files[root as usize].path);
        let direct = self
            .path_index
            .get(format!("{directory}/{name}.rs").as_str());
        let nested = self
            .path_index
            .get(format!("{directory}/{name}/mod.rs").as_str());
        direct.xor(nested).map(|child| self.module_of(*child))
    }

    /// The module `name` written with its body at the top level of `file`.
    fn rust_inline_item(&self, file: u32, name: &str) -> Option<u32> {
        let symbols = &self.facts(file)?.symbols;
        named_indices(&self.named[file as usize].symbols, symbols.len(), name)
            .find(|&index| {
                let item = &symbols[index];
                item.name.as_str() == name
                    && item.parent.is_none()
                    && item.kind() == SymKind::Mod
                    && item.flags & FLAG_DECLARATION == 0
            })
            .map(|index| self.base[file as usize] + index as u32)
    }

    /// Resolves a Rust path prefix (`crate::a::b`, `super::x`, `other_crate::y`).
    pub(super) fn rust_path(&self, file: u32, segments: &[&str]) -> Option<Target> {
        if let [prefix @ ("crate" | "super" | "self"), rest @ ..] = segments
            && let Some(owner) = self.rust_suite_roots.get(&file)
        {
            let root = (*owner)?;
            let base = match *prefix {
                "self" => file,
                "super" if root == file => return None,
                _ => root,
            };
            let mut target = Target::Module(self.module_of(base));
            for segment in rest {
                target = self.rust_member(file, &target, segment)?;
            }
            return Some(target);
        }
        let module = self.module_of(file);
        let key = self.modules.modules[module as usize].key.as_str();
        let (crate_name, current) = key.split_once("::").unwrap_or((key, ""));
        let current_path: Vec<&str> = if current.contains('/') || current.starts_with("tests::") {
            Vec::new()
        } else {
            current.split("::").filter(|s| !s.is_empty()).collect()
        };
        let mut path: Vec<&str>;
        let mut rest = segments;
        let mut crate_name = crate_name.to_owned();
        match segments.first().copied()? {
            "crate" => {
                path = Vec::new();
                rest = &segments[1..];
            }
            "self" => {
                path = current_path.clone();
                rest = &segments[1..];
            }
            "super" => {
                path = current_path.clone();
                while rest.first() == Some(&"super") {
                    path.pop();
                    rest = &rest[1..];
                }
            }
            // `pub use inner::Writer;` beside `mod inner { .. }` of the same file.
            first if let Some(inline) = self.rust_inline_item(file, first) => {
                let mut target = Target::Symbols(smallvec::smallvec![inline]);
                for segment in &segments[1..] {
                    target = self.rust_member(file, &target, segment)?;
                }
                return Some(target);
            }
            first => {
                // `extern crate name as alias;` renames the crate within this file.
                let first = self
                    .facts(file)
                    .and_then(|facts| {
                        facts.imports.iter().find(|import| {
                            import.names.is_empty() && import.alias.as_deref() == Some(first)
                        })
                    })
                    .map_or(first, |import| import.spec.as_str());
                let library = self.rust_crate_root(first).is_some();
                if library && first != crate_name {
                    crate_name = first.to_owned();
                    path = Vec::new();
                    rest = &segments[1..];
                } else {
                    let mut child = current_path.clone();
                    child.push(first);
                    if self
                        .modules
                        .get(&format!("{crate_name}::{}", child.join("::")))
                        .is_some()
                    {
                        path = current_path.clone();
                    } else if self
                        .modules
                        .get(&format!("{crate_name}::{first}"))
                        .is_some()
                    {
                        path = Vec::new();
                    } else if library {
                        // Binaries, tests, benches and examples name the library of their package.
                        path = Vec::new();
                        rest = &segments[1..];
                    } else if let Some((types, _)) = self.resolve_type(file, None, None, first) {
                        let mut target = Target::Symbols(types);
                        for segment in &segments[1..] {
                            target = self.rust_member(file, &target, segment)?;
                        }
                        return Some(target);
                    } else {
                        return Some(Target::External(first.to_owned()));
                    }
                }
            }
        }
        let base = self
            .modules
            .get(&format!("{crate_name}::{}", path.join("::")))
            .or_else(|| {
                // The crate of an explicit `[[bin]] path` has its root module under the target.
                let root = self
                    .modules
                    .rust_target_root_of(&self.input.files[file as usize].path)
                    .filter(|_| path.is_empty())?;
                self.path_index.get(root).map(|&root| self.module_of(root))
            })?;
        let mut target = Target::Module(base);
        // A re-export leaves the module tree `path` describes; members follow the target from there.
        let mut left_tree = false;
        for segment in rest {
            let mut next_path = path.clone();
            next_path.push(segment);
            if !left_tree
                && let Some(child) = self
                    .modules
                    .get(&format!("{crate_name}::{}", next_path.join("::")))
            {
                // A build can select either `mod imp;` or `use std::io as imp;`.
                // A path through that name cannot prove a local target.
                if matches!(target, Target::Module(parent) if parent == module)
                    && let Some(external @ Target::External(_)) =
                        self.rust_private_use(file, module, segment)
                {
                    return Some(external);
                }
                path = next_path;
                target = Target::Module(child);
            } else {
                target = self.rust_member(file, &target, segment)?;
                left_tree = true;
            }
        }
        Some(target)
    }

    /// Function, type or constant `name` of a target. A module of that name is something else:
    /// `mod wrap; pub use wrap::wrap;`.
    pub(super) fn rust_value_member(&self, file: u32, base: &Target, name: &str) -> Option<Target> {
        let found = self.rust_member(file, base, name)?;
        let (Target::Module(_), Target::Module(module)) = (&found, base) else {
            return Some(found);
        };
        let own: Ids = self
            .module_symbol(*module, name, None)
            .into_iter()
            .filter(|&symbol| {
                self.symbols[symbol as usize].kind != SymKind::Mod
                    && !self.rust_associated_type(symbol)
            })
            .collect();
        if !own.is_empty() {
            return Some(Target::Symbols(own));
        }
        self.rust_reexport(*module, name)
            .filter(|target| matches!(target, Target::Symbols(_)))
            .or(Some(found))
    }

    /// Member `name` of a target: a symbol of a module, or an associated item of a type.
    pub(super) fn rust_member(&self, file: u32, base: &Target, name: &str) -> Option<Target> {
        match base {
            Target::Module(module) => {
                // A child module wins over its `mod name;` declaration symbol.
                let key = &self.modules.modules[*module as usize].key;
                let child = match self.modules.files_of(*module) {
                    &[root] if self.rust_suite_roots.get(&root) == Some(&Some(root)) => {
                        let symbols = &self.surface(root)?.symbols;
                        let mut declarations =
                            named_indices(&self.named[root as usize].symbols, symbols.len(), name)
                                .filter(|&index| {
                                    let item = &symbols[index];
                                    item.name.as_str() == name
                                        && item.parent.is_none()
                                        && item.kind() == SymKind::Mod
                                        && item.flags & FLAG_DECLARATION != 0
                                });
                        match declarations.next() {
                            Some(index) if declarations.next().is_none() => {
                                self.rust_declared_child(root, index as u32, name)
                            }
                            _ => None,
                        }
                    }
                    _ => self.rust_child(key, name),
                };
                if let Some(child) = child {
                    return Some(Target::Module(child));
                }
                // `mod name;` declarations lose to the child file module above and never
                // carry members themselves; inline modules are members of their parent.
                let found: Ids = self
                    .module_symbol(*module, name, None)
                    .into_iter()
                    .filter(|&symbol| {
                        let member = &self.symbols[symbol as usize];
                        // `type Item = ..` of an `impl` belongs to its owner, not to the module.
                        (member.kind != SymKind::Mod || member.flags & facts::FLAG_DECLARATION == 0)
                            && !self.rust_associated_type(symbol)
                    })
                    .collect();
                if found.is_empty() {
                    return self
                        .rust_reexport(*module, name)
                        .or_else(|| self.rust_private_use(file, *module, name));
                }
                Some(Target::Symbols(found))
            }
            Target::Symbols(symbols) => {
                let found: Ids = symbols
                    .iter()
                    .flat_map(|&symbol| self.members(symbol, name))
                    .collect();
                if let (true, &[module]) = (found.is_empty(), symbols.as_slice()) {
                    return self.rust_inline_reexport(module, name);
                }
                (!found.is_empty()).then_some(Target::Symbols(found))
            }
            Target::External(external) => {
                let _ = file;
                Some(Target::External(external.clone()))
            }
        }
    }

    /// What `mod name { pub use super::rows::*; }` re-exports as `name`.
    fn rust_inline_reexport(&self, module: u32, name: &str) -> Option<Target> {
        let block = &self.symbols[module as usize];
        if block.kind != SymKind::Mod || block.flags & FLAG_DECLARATION != 0 {
            return None;
        }
        let _guard = DepthGuard::enter()?;
        let file = block.file;
        let facts = self.facts(file)?;
        let inner = |line: u32| {
            facts.symbols.iter().any(|other| {
                other.kind() == SymKind::Mod
                    && other.line > block.line
                    && other.line <= line
                    && line <= other.end_line
            })
        };
        let around = std::iter::successors(Some(module), |&id| {
            Some(self.symbols[id as usize].parent).filter(|&parent| parent != NONE)
        });
        let depth = around.count();
        let lines = facts.imports.iter().filter(|import| {
            import.reexport
                && (block.line..=block.end_line).contains(&import.line)
                && !inner(import.line)
        });
        let mut found = [None, None];
        for import in lines {
            let Some(imported) = import.names.first() else {
                continue;
            };
            let glob = imported == "*";
            if !glob && import.alias.as_ref().unwrap_or(imported) != name {
                continue;
            }
            let segments: Vec<&str> = import.spec.split("::").filter(|s| !s.is_empty()).collect();
            // The modules inside of the file are levels in front of the one of the file.
            let up = segments.iter().take_while(|it| **it == "super").count();
            let target = if up > 0 && up < depth {
                None
            } else if up > 0 {
                let mut path = vec!["super"; up - depth];
                if path.is_empty() {
                    path.push("self");
                }
                path.extend(&segments[up..]);
                self.rust_path(file, &path)
            } else {
                self.rust_path(file, &segments)
            };
            let member = target
                .filter(|base| !matches!(base, Target::External(_)))
                .and_then(|base| {
                    self.rust_value_member(file, &base, if glob { name } else { imported })
                });
            let place = &mut found[usize::from(glob)];
            if place.is_none() {
                *place = member;
            }
        }
        let [named, open] = found;
        named.or(open)
    }

    /// What a plain `use` line of `module` names `name`: visible in the module and below it.
    fn rust_private_use(&self, file: u32, module: u32, name: &str) -> Option<Target> {
        let own = &self.modules.modules[self.module_of(file) as usize].key;
        if !rust_encloses(&self.modules.modules[module as usize].key, own) {
            return None;
        }
        remembered((module, false), name, || self.rust_use_of(module, name))
    }

    fn rust_use_of(&self, module: u32, name: &str) -> Option<Target> {
        self.modules
            .files_of(module)
            .iter()
            .copied()
            .find_map(|source| {
                let facts = self.facts(source)?;
                let import = facts.imports.iter().find(|import| {
                    !import.reexport
                        && import
                            .alias
                            .as_ref()
                            .or(import.names.first())
                            .map(Name::as_str)
                            == Some(name)
                        && !inside_item(facts, import.line)
                })?;
                let imported = import.names.first()?;
                let segments: Vec<&str> =
                    import.spec.split("::").filter(|s| !s.is_empty()).collect();
                if segments.is_empty() {
                    return self.rust_root_segment(source, imported);
                }
                let base = self.rust_import_base(source, facts, import.line, 0, &segments)?;
                self.rust_member(source, &base, imported)
            })
    }

    /// What a module re-exports as `name`: `pub use` items and globs, `pub extern crate`.
    fn rust_reexport(&self, module: u32, name: &str) -> Option<Target> {
        let files = self.rust_reexporting.get(&module)?;
        remembered((module, true), name, || self.rust_reexport_in(files, name))
    }

    fn rust_reexport_in(&self, files: &[u32], name: &str) -> Option<Target> {
        // An explicit item shadows every glob, whatever the order of the `use` lines. Several of
        // one kind differ by the build: `#[cfg(unix)] pub use unix::*;`.
        let mut several = Ids::new();
        // `#[cfg(feature = "std")] pub use std::io::Write;` beside one of the project.
        let mut external = None;
        for globs in [false, true] {
            for &file in files {
                let Some(facts) = self.facts(file) else {
                    continue;
                };
                for import in facts.imports.iter().filter(|import| import.reexport) {
                    let Some(imported) = import.names.first() else {
                        if !globs && import.alias.as_ref().unwrap_or(&import.spec) == name {
                            return self.rust_root_segment(file, &import.spec);
                        }
                        continue;
                    };
                    let glob = imported == "*";
                    if glob != globs || (!glob && import.alias.as_ref().unwrap_or(imported) != name)
                    {
                        continue;
                    }
                    let segments: Vec<&str> =
                        import.spec.split("::").filter(|s| !s.is_empty()).collect();
                    let target = if segments.is_empty() {
                        self.rust_root_segment(file, imported)
                    } else {
                        // A glob of an external crate proves nothing about this name.
                        self.rust_import_base(file, facts, import.line, 0, &segments)
                            .filter(|base| !glob || !matches!(base, Target::External(_)))
                            .and_then(|base| {
                                self.rust_value_member(
                                    file,
                                    &base,
                                    if glob { name } else { imported },
                                )
                            })
                    };
                    match target {
                        Some(Target::Symbols(symbols)) => several.extend(symbols),
                        Some(target @ Target::External(_)) => external = Some(target),
                        Some(target) if several.is_empty() => return Some(target),
                        _ => {}
                    }
                }
            }
            if external.is_some() {
                return external;
            }
            if !several.is_empty() {
                break;
            }
        }
        several.sort_unstable();
        several.dedup();
        (!several.is_empty()).then_some(Target::Symbols(several))
    }

    /// Element type of a `const` or `static` named `name`, from its declaration `: &[&dyn T] =`.
    pub(super) fn rust_collection_element(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
    ) -> Option<(Ids, Confidence)> {
        let symbol = match imports.names.get(name) {
            Some(Target::Symbols(symbols)) => symbols.first().copied(),
            _ => self
                .module_symbol(self.module_of(file), name, None)
                .first()
                .copied(),
        }?;
        let record = &self.symbols[symbol as usize];
        let local = (symbol - self.base[record.file as usize]) as usize;
        let signature = &self.facts(record.file)?.symbols.get(local)?.signature;
        let (_, declared) = signature.split_once(':')?;
        let declared = declared.split('=').next()?.trim();
        let declared = declared.trim_start_matches('&');
        let declared = declared.strip_prefix("'static ").unwrap_or(declared).trim();
        let element = declared.strip_prefix('[')?.split([';', ']']).next()?;
        let element = crate::extract::engine::type_name(element);
        self.resolve_type(record.file, None, None, &element)
            .map(|(types, _)| (types, Confidence::Inferred))
    }

    /// `self::name` (qualifier `self::`, unlike the receiver of `self.name()`), `super::name` and
    /// `crate::name` from `scope`: inline modules around the scope count as path levels before the
    /// module of the file.
    pub(super) fn rust_relative_member(
        &self,
        file: u32,
        scope: Option<u32>,
        qualifier: &str,
        name: &str,
    ) -> Option<Ids> {
        let facts = self.facts(file)?;
        let mut inline = Vec::new();
        let mut current = scope;
        while let Some(index) = current {
            let symbol = facts.symbols.get(index as usize)?;
            if symbol.kind() == SymKind::Mod {
                inline.push(index);
            }
            current = symbol.parent;
        }
        let (enclosing, path) = match qualifier {
            "self::" => (inline.first(), "self"),
            "super" => (
                inline.get(1),
                if inline.is_empty() { "super" } else { "self" },
            ),
            _ => (None, "crate"),
        };
        if let Some(&module) = enclosing {
            let base = self.base[file as usize];
            let found: Ids = facts
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.parent == Some(module)
                        && *symbol.name == *name
                        && symbol.kind() != SymKind::Mod
                })
                .map(|(index, _)| base + index as u32)
                .collect();
            return (!found.is_empty()).then_some(found);
        }
        let module = self.rust_path(file, &[path])?;
        match self.rust_value_member(file, &module, name)? {
            Target::Symbols(symbols) => Some(symbols),
            _ => None,
        }
    }

    // ---------------------------------------------------------------- lookups

    /// Members `name` of the inline module path `qualifier` declared in `file`.
    pub(super) fn rust_inline_module(&self, file: u32, qualifier: &str, name: &str) -> Option<Ids> {
        let facts = self.facts(file)?;
        let base = self.base[file as usize];
        let mut parent: Option<u32> = None;
        let mut external_target = None;
        for segment in qualifier.split("::") {
            if let Some(target) = external_target.as_ref() {
                external_target = self.rust_member(file, target, segment);
                if external_target.is_none() {
                    return Some(Ids::new());
                }
                continue;
            }
            let mut named = self.named_symbols(file, facts, segment);
            let (found, _) = named.find(|(_, symbol)| {
                symbol.kind() == SymKind::Mod
                    && *symbol.name == *segment
                    && (parent.is_none() || symbol.parent == parent)
            })?;
            parent = Some(found as u32);
            if let Some(reference) = self.rust_path_refs.get(&(file, found as u32)).copied() {
                let Some(module) = self.modules.rust_path_module(file, reference) else {
                    return Some(Ids::new());
                };
                external_target = Some(Target::Module(module));
            }
        }
        if let Some(target) = external_target {
            return match self.rust_member(file, &target, name) {
                Some(Target::Symbols(symbols)) => Some(symbols),
                Some(Target::Module(_) | Target::External(_)) => Some(Ids::new()),
                None => Some(Ids::new()),
            };
        }
        let module = parent?;
        let members: Ids = self
            .named_symbols(file, facts, name)
            .filter(|(_, symbol)| symbol.parent == Some(module) && *symbol.name == *name)
            .map(|(local, _)| base + local as u32)
            .collect();
        (!members.is_empty()).then_some(members)
    }

    /// Resolves a Rust function type parameter only through its source-backed trait bounds.
    /// `Some(empty)` means the binding is generic but no local trait target is provable, which
    /// prevents a same-named concrete type elsewhere in the crate from becoming a false target.
    pub(super) fn rust_generic_bound_types(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        parameter: &str,
    ) -> Option<Ids> {
        if self.file_type(file) != Some(FileType::Rust) {
            return None;
        }
        let scope = scope?;
        let key = (file, scope);
        if !self
            .rust_generic_parameters
            .get(&key)
            .is_some_and(|parameters| parameters.iter().any(|known| **known == *parameter))
        {
            return None;
        }
        let mut traits = Vec::new();
        for (_, bound) in self
            .rust_generic_bounds
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|(known, _)| **known == *parameter)
        {
            let Some((types, Confidence::Exact)) =
                self.resolve_type(file, Some(imports), Some(scope), bound)
            else {
                continue;
            };
            for trait_symbol in types {
                if self.symbols[trait_symbol as usize].kind == SymKind::Trait
                    && !traits.contains(&trait_symbol)
                {
                    traits.push(trait_symbol);
                }
            }
        }
        Some(traits.into())
    }

    /// The `type Error` that `Self::Error`, `S::Error` or `<S as Sink>::Error` names in the trait
    /// the path proves. Inside an `impl` it is an alias of the type written next to it.
    pub(super) fn rust_associated(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        qualifier: &str,
        name: &str,
    ) -> Option<u32> {
        let owners = if let Some(inner) = qualifier.strip_prefix('<') {
            let inner = inner.strip_suffix('>')?;
            let (_, path) = inner
                .match_indices(" as ")
                .map(|(at, separator)| (&inner[..at], &inner[at + separator.len()..]))
                .find(|(value, _)| value.matches('<').count() == value.matches('>').count())?;
            let path = path.split('<').next()?;
            self.resolve_type(file, Some(imports), scope, path)
                .filter(|(_, confidence)| *confidence == Confidence::Exact)?
                .0
        } else if qualifier == "Self" {
            self.owner_type(file, scope)?
        } else {
            scope_chain(self.facts(file)?, scope).find_map(|local| {
                self.rust_generic_bound_types(file, imports, Some(local), qualifier)
            })?
        };
        let mut found: Ids = smallvec::SmallVec::new();
        for owner in owners {
            if self.symbols[owner as usize].kind != SymKind::Trait {
                continue;
            }
            let inherited = self.supertypes.get(&owner).into_iter().flatten().copied();
            for declaring in std::iter::once(owner).chain(inherited) {
                let target = &self.symbols[declaring as usize];
                let base = self.base[target.file as usize];
                let symbols = &self.surface(target.file)?.symbols;
                let named = &self.named[target.file as usize].symbols;
                found.extend(
                    named_indices(named, symbols.len(), name)
                        .filter(|&local| {
                            let symbol = &symbols[local];
                            symbol.name == name
                                && symbol.kind() == SymKind::Alias
                                && symbol.parent == Some(declaring - base)
                        })
                        .map(|local| base + local as u32),
                );
            }
        }
        found.sort_unstable();
        found.dedup();
        match found.as_slice() {
            &[only] => Some(only),
            _ => None,
        }
    }

    /// Whether a qualified path leaves the root, respecting locally imported module aliases.
    pub(super) fn rust_external_path(&self, file: u32, imports: &Imports, path: &str) -> bool {
        if !path.contains("::") || path.starts_with("Self::") {
            return false;
        }
        let segments: Vec<&str> = path.split("::").collect();
        let target = if let Some(root) = imports.names.get(segments[0]) {
            segments[1..]
                .iter()
                .try_fold(root.clone(), |target, segment| {
                    self.rust_member(file, &target, segment)
                })
        } else {
            self.rust_path(file, &segments)
        };
        matches!(target, Some(Target::External(_)))
    }

    /// Keep standard result layers apart from methods declared on a local type of the same name.
    pub(super) fn rust_result<'r>(
        &self,
        file: u32,
        scope: Option<u32>,
        mut result: &'r str,
    ) -> (&'r str, usize) {
        let mut layers = 0;
        loop {
            let Some((outer, inner)) = result.trim_start().split_once('<') else {
                return (result, layers);
            };
            let outer = outer.trim();
            let declared = self.resolve_type(file, None, scope, outer);
            let unwraps = match &declared {
                Some((types, _)) if types.iter().all(|&id| self.rust_wraps_parameter(id)) => true,
                Some((_, Confidence::Exact)) => false,
                _ => matches!(
                    outer,
                    "Result"
                        | "Option"
                        | "io::Result"
                        | "anyhow::Result"
                        | "std::result::Result"
                        | "core::result::Result"
                        | "std::option::Option"
                        | "core::option::Option"
                ),
            };
            if !unwraps {
                return (result, layers);
            }
            layers += 1;
            result = inner;
        }
    }

    /// Field type of a tuple-struct pattern binding: `pattern:PATH#INDEX` plus the match
    /// scrutinee (`~EXPR`) for unqualified variants, proven through the variant table.
    /// `Ok`/`Err`/`Some` stay unresolved: generic arguments live in no fact.
    pub(super) fn rust_variant_field_type(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        coded: &str,
    ) -> Option<(Ids, Confidence)> {
        let (head, scrutinee) = coded
            .split_once('~')
            .map_or((coded, None), |(head, tail)| (head, Some(tail)));
        let (path, index) = head.rsplit_once('#')?;
        let index = index.parse().ok()?;
        let (enum_path, variant) = match split_path(path) {
            Some((head, tail)) if !head.is_empty() && !tail.is_empty() => (Some(head), tail),
            None if !path.is_empty() => (None, path),
            _ => return None,
        };
        let scrutinee = scrutinee.filter(|text| !text.is_empty());
        let pattern = VariantPattern {
            enum_path,
            variant,
            index,
            scrutinee,
        };
        self.variant_table_field(file, imports, scope, binding, &pattern)
    }

    /// Declared variant-field type through the enum of a qualified path or scrutinee.
    fn variant_table_field(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        pattern: &VariantPattern,
    ) -> Option<(Ids, Confidence)> {
        let (mut enums, confidence) = match pattern.enum_path {
            Some(path) => self.resolve_type(file, Some(imports), scope, path)?,
            None => self.scrutinee_types(file, imports, scope, binding, pattern.scrutinee?)?,
        };
        enums.retain(|symbol| self.symbols[*symbol as usize].kind == SymKind::Enum);
        let &[owner] = enums.as_slice() else {
            return None;
        };
        let owner_file = self.symbols[owner as usize].file;
        let local = owner - self.base[owner_file as usize];
        let fields = &self.facts(owner_file)?.variant_fields;
        let group = (local, pattern.variant);
        let start = fields.partition_point(|field| (field.owner, field.variant.as_str()) < group);
        let rest = &fields[start..];
        let end = rest.partition_point(|field| (field.owner, field.variant.as_str()) == group);
        let fields = &rest[..end];
        let index = if pattern.index < 0 {
            i64::from(fields.last()?.index) + 1 + pattern.index
        } else {
            pattern.index
        };
        let index = u32::try_from(index).ok()?;
        let field = &fields[fields
            .binary_search_by_key(&index, |field| field.index)
            .ok()?];
        let declared = field.type_name.as_str();
        if let Some((types, field_confidence)) =
            self.resolve_type(owner_file, None, Some(local), declared)
        {
            return Some((types, confidence.max(field_confidence)));
        }
        // `Either::A(a)` in `impl<A: Transport> Transport for Either<A, B>`: the bound of `A`.
        self.owner_type(file, scope)
            .filter(|types| types.contains(&owner))
            .and_then(|_| self.rust_generic_bound_types(file, imports, scope, declared))
            .filter(|bounds| !bounds.is_empty())
            .map(|bounds| (bounds, Confidence::Inferred))
    }

    /// Types of a match scrutinee: a call result like a call binding, else a receiver chain.
    fn scrutinee_types(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        scrutinee: &str,
    ) -> Option<(Ids, Confidence)> {
        if scrutinee.contains('(') {
            let receiver = Binding {
                scope,
                name: String::new().into(),
                type_name: scrutinee.into(),
                line: binding.line,
                visibility: None,
                value_byte: binding.value_byte,
                declared: false,
            };
            return self.binding_type(file, imports, scope, &receiver);
        }
        let chain: Vec<&str> = scrutinee.trim_start_matches('*').split('.').collect();
        if chain.is_empty() || !chain.iter().all(|segment| is_identifier(segment)) {
            return None;
        }
        let reference = Ref {
            kind: RefKind::Type,
            name: String::new().into(),
            qualifier: None,
            scope,
            line: binding.line,
            byte: binding.value_byte,
            arity: facts::NO_ARITY,
        };
        match self.receiver_type(file, imports, &reference, &chain) {
            Receiver::Known(types, confidence) => Some((types, confidence)),
            _ => None,
        }
    }
}
