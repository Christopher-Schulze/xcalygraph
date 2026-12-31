//! JVM module rules (`docs/documentation.md`, Languages): packages from the package declaration, shared by
//! Java, Kotlin, Scala and Groovy; single-type, wildcard and static imports; members of the
//! enclosing class visible without `this`.

use super::Ids;
use super::{Confidence, HashSet, Imports, Index, Outcome, Target};
use crate::domain::facts::{self, Facts, SymKind};
use crate::domain::filetype::FileType;

/// Package prefixes of the platform and language runtimes: never external dependencies.
const PLATFORM: [&str; 9] = [
    "java.", "javax.", "jdk.", "sun.", "kotlin.", "kotlinx.", "scala.", "groovy.", "android.",
];

pub(super) fn is_jvm(file_type: Option<FileType>) -> bool {
    matches!(
        file_type,
        Some(FileType::Java | FileType::Kotlin | FileType::Scala | FileType::Groovy)
    )
}

/// Module key of a JVM package.
pub(super) fn package_key(package: &str) -> String {
    format!("jvm:{package}")
}

pub(super) fn is_dotnet(file_type: Option<FileType>) -> bool {
    matches!(
        file_type,
        Some(FileType::CSharp | FileType::VbNet | FileType::Razor | FileType::Xaml)
    )
}

/// JVM and .NET: names come from the class body, the package or namespace and imports only;
/// members of the enclosing class need no `this`.
pub(super) fn is_class_based(file_type: Option<FileType>) -> bool {
    is_jvm(file_type) || is_dotnet(file_type) || file_type == Some(FileType::Php)
}

/// Languages where the simple name of a nested type counts inside its enclosing type alone: the
/// type of a field is looked up in the class that declares it.
pub(super) fn nests_types(file_type: Option<FileType>) -> bool {
    super::cfamily::is_cfamily(file_type)
        || is_class_based(file_type)
        || file_type == Some(FileType::Swift)
}

/// Class bodies where members need no `this`: JVM, .NET and C++.
pub(super) fn has_implicit_this(file_type: Option<FileType>) -> bool {
    // PHP calls methods only through `$this->`; a bare call is a function.
    (is_class_based(file_type) && file_type != Some(FileType::Php))
        || matches!(
            file_type,
            Some(
                FileType::Cpp
                    | FileType::Swift
                    | FileType::Ruby
                    | FileType::Dart
                    | FileType::Elixir
                    | FileType::Pascal
                    | FileType::Solidity
                    | FileType::Apex
            )
        )
}

/// Module key of a JVM package or .NET namespace.
pub(super) fn namespace_key(file_type: Option<FileType>, name: &str) -> String {
    if is_dotnet(file_type) {
        super::dotnet::namespace_key(name)
    } else if file_type == Some(FileType::Php) {
        format!("php:{name}")
    } else {
        package_key(name)
    }
}

/// Types of Kotlin that no other type is below.
fn is_basic(name: &str) -> bool {
    matches!(
        name,
        "String" | "Int" | "Long" | "Short" | "Byte" | "Double" | "Float" | "Boolean" | "Char"
    )
}

impl Index<'_> {
    pub(super) fn jvm_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            for name in &import.names {
                let local = import.alias.unwrap_or(*name);
                if let Some(class_path) = import.spec.strip_prefix("static:") {
                    self.jvm_static_import(file, class_path, name, local.to_string(), imports);
                    continue;
                }
                let Some(module) = self
                    .modules
                    .get(&namespace_key(self.file_type(file), &import.spec))
                else {
                    if self.file_type(file) == Some(FileType::Scala)
                        && let Some(targets) =
                            self.scala_relative_import_targets(file, &import.spec)
                    {
                        imports.modules.push(self.module_of(file));
                        if name == "*" {
                            for target in targets.into_vec() {
                                self.import_members(file, target, imports);
                            }
                        } else {
                            let members: Ids = targets
                                .iter()
                                .flat_map(|&target| self.members(target, name))
                                .collect();
                            if !members.is_empty() {
                                self.push_symbols(
                                    file,
                                    members.into_vec(),
                                    local.to_string(),
                                    imports,
                                );
                            }
                        }
                        continue;
                    }
                    // `import a.b.Outer.Inner`: the spec names a class of a package.
                    match self.jvm_class_path(file, &import.spec) {
                        Some((module, outers)) if name != "*" => {
                            imports.modules.push(module);
                            let types: Ids = self
                                .types
                                .get(&(module, name.as_str()))
                                .into_iter()
                                .flatten()
                                .copied()
                                .filter(|&symbol| {
                                    outers.contains(&self.symbols[symbol as usize].parent)
                                })
                                .collect();
                            if !types.is_empty() {
                                self.push_symbols(
                                    file,
                                    types.into_vec(),
                                    local.to_string(),
                                    imports,
                                );
                            } else {
                                // Scala `import a.b.Util.{f, g}`: members of the object.
                                let members: Ids = outers
                                    .iter()
                                    .flat_map(|&outer| self.members_direct(outer, name))
                                    .collect();
                                if !members.is_empty() {
                                    self.push_symbols(
                                        file,
                                        members.into_vec(),
                                        local.to_string(),
                                        imports,
                                    );
                                }
                            }
                        }
                        Some((module, outers)) => {
                            // Scala `import a.b.Util._`: every member of the object or class.
                            imports.modules.push(module);
                            for outer in outers {
                                self.import_members(file, outer, imports);
                            }
                        }
                        None => self.jvm_external(&import.spec, name, local.to_string(), imports),
                    }
                    continue;
                };
                imports.modules.push(module);
                if name == "*" {
                    imports.globs.push(module);
                    continue;
                }
                let mut found = self.module_symbol(module, name, None);
                if self.file_type(file) == Some(FileType::Php) {
                    // Applications side by side declare the same `App\Models\User`.
                    self.retain_nearest(file, &mut found);
                }
                if found.is_empty() {
                    // Kotlin top-level functions and Scala objects may live in sub-packages.
                    if let Some(child) = self.modules.get(&namespace_key(
                        self.file_type(file),
                        &format!("{}.{name}", import.spec),
                    )) {
                        imports
                            .names
                            .insert(local.to_string(), Target::Module(child));
                    }
                    continue;
                }
                self.push_symbols(file, found.into_vec(), local.to_string(), imports);
            }
        }
    }

    /// Scala relative import paths (`import CoreServicesApi.INSTANCE._` inside the package):
    /// walk package types, nested types and stable values to the type whose members are
    /// imported.
    fn scala_relative_import_targets(&self, file: u32, spec: &str) -> Option<Ids> {
        let segments: Vec<&str> = spec
            .split('.')
            .filter(|segment| !segment.is_empty())
            .collect();
        let (first, rest) = segments.split_first()?;
        let module = self.module_of(file);
        let mut current: Ids = self
            .module_symbol(module, first, Some(|kind: SymKind| kind.is_type()))
            .into_iter()
            .collect();
        if current.is_empty() {
            return None;
        }
        for segment in rest {
            let mut next: Ids = Ids::new();
            for &owner in &current {
                let nested: Ids = self
                    .members_direct(owner, segment)
                    .into_iter()
                    .filter(|&member| self.symbols[member as usize].kind.is_type())
                    .collect();
                if !nested.is_empty() {
                    next.extend(nested);
                    continue;
                }
                if let Some(type_name) = self.field_types.get(&(owner, segment)) {
                    let owner_file = self.symbols[owner as usize].file;
                    let scope = Some(owner - self.base[owner_file as usize]);
                    if let Some((types, _)) = self.resolve_type(owner_file, None, scope, type_name)
                    {
                        if types
                            .iter()
                            .any(|&t| self.symbols[t as usize].kind == SymKind::Iface)
                        {
                            next.extend(
                                types
                                    .into_iter()
                                    .filter(|&t| self.symbols[t as usize].kind == SymKind::Iface),
                            );
                        } else {
                            next.extend(types);
                        }
                    }
                }
            }
            if next.is_empty() {
                return None;
            }
            next.sort_unstable();
            next.dedup();
            current = next;
        }
        (!current.is_empty()).then_some(current)
    }

    /// `List(1)` is a method, of the class around the call or of an `import static`, and
    /// `new SQL()` a class, whatever method has its name.
    pub(super) fn java_named_like_a_class(
        &self,
        file: u32,
        imports: &Imports,
        reference: &facts::Ref,
        called: bool,
    ) -> Option<Outcome> {
        let name = reference.name.as_str();
        let method = |id: &u32| {
            let symbol = &self.symbols[*id as usize];
            let around = self.symbols.get(symbol.parent as usize);
            symbol.kind.is_callable() && around.is_none_or(|class| class.name != symbol.name)
        };
        let mut found = self.enclosing_members(file, reference.scope, name);
        found.retain(|id| method(id));
        if !called {
            return (!found.is_empty()).then(|| {
                self.resolve_type(file, Some(imports), reference.scope, name)
                    .map_or(Outcome::External, |(types, confidence)| {
                        super::pick(&types, confidence)
                    })
            });
        }
        if found.is_empty()
            && let Some(Target::Symbols(named)) = imports.names.get(name)
        {
            found = named.iter().copied().filter(method).collect();
        }
        if found.is_empty() {
            let all = self.facts(file)?.imports.iter();
            let stars = all.filter(|import| import.names.iter().any(|name| name == "*"));
            for import in stars {
                if let Some(path) = import.spec.strip_prefix("static:")
                    && let Some((_, classes)) = self.jvm_class_path(file, path)
                {
                    let members = classes.iter().flat_map(|&id| self.members(id, name));
                    found.extend(members.filter(method));
                }
            }
        }
        (!found.is_empty())
            .then(|| super::pick_members(self, found, Confidence::Exact, reference.arity))
    }

    /// The class behind `a.b.Outer.Inner` and the package it stands in.
    pub(super) fn jvm_class_path(&self, file: u32, path: &str) -> Option<(u32, Ids)> {
        let is_type = |kind: SymKind| kind.is_type();
        let mut end = path.len();
        loop {
            end = path[..end].rfind('.')?;
            let key = namespace_key(self.file_type(file), &path[..end]);
            let Some(module) = self.modules.get(&key) else {
                continue;
            };
            let mut classes = path[end + 1..].split('.');
            let mut found = self.module_symbol(module, classes.next()?, Some(is_type));
            for class in classes {
                let named = self.types.get(&(module, class)).into_iter().flatten();
                found = named
                    .copied()
                    .filter(|&id| found.contains(&self.symbols[id as usize].parent))
                    .collect();
            }
            return (!found.is_empty()).then_some((module, found));
        }
    }

    /// `import static a.b.C.m`: members `m` of class `C`; for `*` the module of the class is enough.
    fn jvm_static_import(
        &self,
        file: u32,
        class_path: &str,
        name: &str,
        local: String,
        imports: &mut Imports,
    ) {
        let Some((module, classes)) = self.jvm_class_path(file, class_path) else {
            self.jvm_external(class_path, name, local, imports);
            return;
        };
        imports.modules.push(module);
        if name == "*" {
            return;
        }
        let members: Ids = classes
            .into_iter()
            .flat_map(|class| self.members(class, name))
            .collect();
        if !members.is_empty() {
            self.push_symbols(file, members.into_vec(), local, imports);
        }
    }

    /// Binds the direct members of `outer` by their names (a wildcard import of a type, Elixir
    /// `import Mod`).
    pub(super) fn import_members(&self, file: u32, outer: u32, imports: &mut Imports) {
        let owner_file = self.symbols[outer as usize].file as usize;
        let end = self
            .base
            .get(owner_file + 1)
            .copied()
            .unwrap_or(self.symbols.len() as u32);
        let mut members: std::collections::BTreeMap<&str, Vec<u32>> = Default::default();
        for member in self.base[owner_file]..end {
            let symbol = &self.symbols[member as usize];
            // Private members (`defp`, Scala `private def`) are not imported, a constructor belongs
            // to its class: `import shop.Store.*`.
            let made =
                symbol.kind.is_callable() && symbol.name == self.symbols[outer as usize].name;
            if symbol.parent == outer && symbol.exported && !(made && is_jvm(self.file_type(file)))
            {
                members
                    .entry(symbol.name.as_str())
                    .or_default()
                    .push(member);
            }
        }
        if !members.is_empty() && owner_file as u32 != file {
            imports.file(owner_file as u32);
        }
        for (name, symbols) in members {
            imports
                .names
                .entry(name.to_owned())
                .or_insert(Target::Symbols(symbols.into()));
        }
    }

    fn push_symbols(&self, file: u32, symbols: Vec<u32>, local: String, imports: &mut Imports) {
        for &symbol in &symbols {
            let target_file = self.symbols[symbol as usize].file;
            if target_file != file {
                imports.file(target_file);
            }
        }
        imports.names.insert(local, Target::Symbols(symbols.into()));
    }

    /// An import outside the root: platform packages are dropped, others are external
    /// dependencies labeled by their first two package segments (`org.junit`).
    fn jvm_external(&self, spec: &str, name: &str, local: String, imports: &mut Imports) {
        let dotted = format!("{spec}.");
        if PLATFORM.iter().any(|prefix| dotted.starts_with(prefix)) {
            if name != "*" {
                imports.names.insert(local, Target::External(String::new()));
            }
            return;
        }
        let label: String = spec.split('.').take(2).collect::<Vec<_>>().join(".");
        if name != "*" {
            imports.names.insert(local, Target::External(label.clone()));
        }
        if !label.is_empty() {
            imports.externals.push(label);
        }
    }

    /// Kotlin extension functions `fun Receiver.name(...)` visible in the file (own package,
    /// imports, wildcard imports, members of the enclosing class): the target of `x.name()` when the receiver type is outside the
    /// root or has no such member. Several candidates are inferred.
    pub(super) fn extension(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        name: &str,
        receiver: Option<&str>,
    ) -> Option<super::Outcome> {
        if is_dotnet(self.file_type(file)) {
            return self.csharp_extension(file, imports, name, receiver);
        }
        if self.file_type(file) == Some(FileType::Rust) {
            let method = self.rust_extension(file, imports, name, receiver)?;
            let confidence = crate::domain::graph::Confidence::Inferred;
            return Some(super::Outcome::Targets(
                smallvec::smallvec![(method, confidence)],
                confidence,
            ));
        }
        if self.file_type(file) != Some(FileType::Kotlin) {
            return None;
        }
        // Member extensions of the enclosing class or object come first.
        let mut candidates = self.enclosing_members(file, scope, name);
        candidates.extend(self.module_symbol(self.module_of(file), name, None));
        if let Some(Target::Symbols(symbols)) = imports.names.get(name) {
            candidates.extend(symbols.iter().copied());
        }
        for &glob in &imports.globs {
            candidates.extend(self.module_symbol(glob, name, None));
        }
        candidates.retain(|&mut candidate| {
            let symbol = &self.symbols[candidate as usize];
            matches!(symbol.kind, SymKind::Fn | SymKind::Method)
                && (symbol.signature.contains(&format!(".{name}("))
                    || symbol.signature.contains(&format!(".{name}<")))
        });
        candidates.sort_unstable();
        candidates.dedup();
        // `row.go()` on a row that nobody types is no `fun String.go()` where classes have a `go`.
        if receiver.is_none() && self.jvm_method_named(name) {
            candidates.retain(|&mut candidate| {
                let symbol = &self.symbols[candidate as usize];
                extension_receiver(&symbol.signature, name)
                    .is_none_or(|extended| !is_basic(simple_type(extended)))
            });
        }
        // Another type can have a member or an extension of that name that nobody sees here.
        let mut proven = false;
        if let Some(receiver) = receiver.map(simple_type) {
            let matching: Ids = candidates
                .iter()
                .copied()
                .filter(|&candidate| {
                    let symbol = &self.symbols[candidate as usize];
                    extension_receiver(&symbol.signature, name)
                        .is_some_and(|declared| declared == receiver)
                })
                .collect();
            if matching.is_empty() {
                candidates.retain(|&mut candidate| {
                    self.can_extend(file, imports, scope, candidate, receiver)
                });
            } else {
                candidates = matching;
                proven = true;
            }
        }
        let confidence = if proven && candidates.len() == 1 {
            crate::domain::graph::Confidence::Exact
        } else {
            crate::domain::graph::Confidence::Inferred
        };
        (!candidates.is_empty()).then(|| {
            super::Outcome::Targets(
                candidates.iter().map(|&c| (c, confidence)).collect(),
                confidence,
            )
        })
    }

    /// Whether a class or interface of Kotlin or Java has a method of the name.
    fn jvm_method_named(&self, name: &str) -> bool {
        self.by_name.get(name).into_iter().flatten().any(|&method| {
            let symbol = &self.symbols[method as usize];
            symbol.kind == SymKind::Method
                && is_jvm(self.file_type(symbol.file))
                && extension_receiver(&symbol.signature, name).is_none()
        })
    }

    /// Whether an extension of another type can still be one of `receiver`: a class of the project
    /// has to be above it, what is above a class of a library is not known.
    fn can_extend(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        extension: u32,
        receiver: &str,
    ) -> bool {
        let symbol = &self.symbols[extension as usize];
        let written = extension_receiver(&symbol.signature, &symbol.name);
        let Some(extended) =
            written.and_then(|written| self.resolve_type(symbol.file, None, None, written))
        else {
            // Nothing stands below a `String`.
            return written.is_none_or(|written| !is_basic(simple_type(written)));
        };
        self.resolve_type(file, Some(imports), scope, receiver)
            .is_some_and(|(types, _)| {
                types.iter().any(|&held| {
                    let above = self.declaring_types(held);
                    extended.0.iter().any(|class| above.contains(class))
                })
            })
    }

    /// `Writer` inside of `fun Writer.send() { .. }`: its members need no name in front, and `this`
    /// is one.
    pub(super) fn extended_type(&self, file: u32, scope: Option<u32>) -> Option<Ids> {
        if self.file_type(file) != Some(FileType::Kotlin) {
            return None;
        }
        let facts = self.facts(file)?;
        let mut current = scope;
        while let Some(local) = current {
            let symbol = facts.symbols.get(local as usize)?;
            if symbol.kind().is_type() {
                return None;
            }
            if symbol.kind().is_callable()
                && let Some(receiver) = extension_receiver(&symbol.signature, &symbol.name)
            {
                let (types, _) = self.resolve_type(file, None, symbol.parent, receiver)?;
                return Some(types);
            }
            current = symbol.parent;
        }
        None
    }

    /// Members `name` of the class enclosing `scope`, its supertypes included: unqualified calls
    /// and constants inside a class body.
    pub(super) fn enclosing_members(&self, file: u32, scope: Option<u32>, name: &str) -> Ids {
        // The receiver of an extension function hides the class around it.
        if let Some(types) = self.extended_type(file, scope) {
            let own: Ids = types
                .iter()
                .flat_map(|&owner| self.members(owner, name))
                .collect();
            if !own.is_empty() {
                return own;
            }
        }
        let Some(types) = self.enclosing_type_chain(file, scope) else {
            return Ids::new();
        };
        // A static class inside of another one has no object of it.
        let inside = types
            .iter()
            .position(|&class| self.is_static_nested(class))
            .unwrap_or(types.len());
        let mut each = types.iter().enumerate().map(|(at, &owner)| {
            let mut members = self.members(owner, name);
            if at > inside {
                members.retain(|&mut member| !self.needs_object(member));
            }
            members
        });
        // The nearest class with the name hides the ones around it; Kotlin goes on outwards when
        // the arguments do not fit.
        let mut found: Ids = if self.file_type(file) == Some(FileType::Kotlin) {
            each.flatten().collect()
        } else {
            each.find(|members| !members.is_empty()).unwrap_or_default()
        };
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Whether a nested class can use nothing that belongs to an object of the class around it: each
    /// one of C#, one of Java that is `static` or no class. The graph does not tell what stands in a
    /// `companion object` of Kotlin, so nothing is said about a class of it.
    fn is_static_nested(&self, class: u32) -> bool {
        let symbol = &self.symbols[class as usize];
        let nested = self
            .symbols
            .get(symbol.parent as usize)
            .is_some_and(|around| around.kind.is_type());
        let states = |word: &str| {
            let head = symbol.signature.split(symbol.name.as_str()).next();
            head.unwrap_or_default()
                .split_whitespace()
                .any(|stated| stated == word)
        };
        nested
            && match self.file_type(symbol.file) {
                Some(FileType::CSharp) => true,
                Some(FileType::Java) => symbol.kind != SymKind::Class || states("static"),
                _ => false,
            }
    }

    /// Whether a method runs on an object of its class.
    fn needs_object(&self, method: u32) -> bool {
        let symbol = &self.symbols[method as usize];
        let head = symbol
            .signature
            .split(&format!("{}(", symbol.name.as_str()))
            .next();
        let head = head.unwrap_or_default();
        let states = |word: &str| head.split_whitespace().any(|stated| stated == word);
        symbol.kind == SymKind::Method && !states("static")
    }

    /// Type of a field of the enclosing class used without `this`: `None` when the class has no
    /// such field, `Some(None)` when the field's type is outside the root.
    pub(super) fn enclosing_field_type(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
    ) -> Option<Option<(Ids, crate::domain::graph::Confidence)>> {
        let around = self.enclosing_type_chain(file, scope);
        let mut types = self.extended_type(file, scope).unwrap_or_default();
        if types.is_empty() {
            types = around?;
        } else {
            types = types
                .iter()
                .flat_map(|&owner| self.declaring_types(owner))
                .chain(around.into_iter().flatten())
                .collect();
        }
        // `Repository.Find()` with a property of the base class.
        if is_dotnet(self.file_type(file)) {
            let mut seen: HashSet<u32> = HashSet::default();
            for owner in std::mem::take(&mut types) {
                if !seen.contains(&owner) {
                    let above = self.declaring_types(owner);
                    types.extend(above.into_iter().filter(|&above| seen.insert(above)));
                }
            }
        }
        // `_cache` is a variable that the class declares, or stands for its property `cache`.
        let mut property = None;
        if self.file_type(file) == Some(FileType::ObjC) {
            types = self.objc_class_parts(&types);
            property = name.strip_prefix('_');
        }
        types.iter().find_map(|&owner| {
            let declared = self.field_types.get(&(owner, name));
            let field_type = declared.or_else(|| {
                property.and_then(|property| self.field_types.get(&(owner, property)))
            })?;
            let owner_file = self.symbols[owner as usize].file;
            let scope = nests_types(self.file_type(owner_file))
                .then(|| owner - self.base[owner_file as usize]);
            Some(self.resolve_type(owner_file, None, scope, field_type))
        })
    }
}

/// Simple name of a type expression: `kotlin.collections.List<T>?` -> `List`.
fn simple_type(text: &str) -> &str {
    let base = text
        .split('<')
        .next()
        .unwrap_or(text)
        .trim()
        .trim_end_matches('?');
    base.rsplit('.').next().unwrap_or(base)
}

/// Receiver type of an extension declaration `fun <T> Receiver<T>.name(...)` in a signature.
fn extension_receiver<'a>(signature: &'a str, name: &str) -> Option<&'a str> {
    let end = signature
        .find(&format!(".{name}("))
        .or_else(|| signature.find(&format!(".{name}<")))?;
    let head = &signature[..end];
    let mut receiver = head
        .rsplit_once("fun ")
        .map_or(head, |(_, rest)| rest)
        .trim();
    if receiver.starts_with('<') {
        let mut depth = 0;
        let close = receiver.char_indices().find_map(|(index, ch)| {
            match ch {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(index)
        })?;
        receiver = receiver[close + 1..].trim();
    }
    Some(simple_type(receiver))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_receivers_come_from_the_declaration() {
        assert_eq!(
            extension_receiver("public fun TypeMirror.asTypeName(): TypeName", "asTypeName"),
            Some("TypeMirror")
        );
        assert_eq!(
            extension_receiver(
                "fun <T : Any> KClass<T>.asTypeName(): ClassName",
                "asTypeName"
            ),
            Some("KClass")
        );
        assert_eq!(
            extension_receiver("internal fun kotlin.String?.shout(n: Int)", "shout"),
            Some("String")
        );
        assert_eq!(extension_receiver("fun plain(): Int", "plain"), None);
    }
}
