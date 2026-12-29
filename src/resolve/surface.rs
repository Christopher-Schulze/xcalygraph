//! Per-file surface (TASK 217): exactly what resolution may read about other files.
//! A file's own resolution reads its full facts; every other file is visible only
//! through this projection, so local data (references, bindings beyond declared
//! returns, search text, envs, texts) cannot leak across files.

use crate::domain::facts::{
    ConfigKey, Coverage, Fields, Import, Manifest, RefKind, SourceIdentity, SourceIdentityKind,
    SymKind, Symbol, TYPEOF_PREFIX, rust_module_path_ref_context,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;
use crate::domain::name::Name;

/// One declared symbol as other files see it: identity and shape, no body text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceSymbol {
    pub kind: Option<SymKind>,
    pub name: Name,
    pub parent: Option<u32>,
    pub owner: Name,
    pub line: u32,
    pub end_line: u32,
    pub signature: Name,
    pub exported: bool,
    pub flags: u8,
}

impl SurfaceSymbol {
    pub fn kind(&self) -> SymKind {
        self.kind.unwrap_or(SymKind::Fn)
    }
}

impl From<&Symbol> for SurfaceSymbol {
    fn from(symbol: &Symbol) -> Self {
        Self {
            kind: symbol.kind,
            name: symbol.name,
            parent: symbol.parent,
            owner: symbol.owner,
            line: symbol.line,
            end_line: symbol.end_line,
            signature: symbol.signature,
            exported: symbol.exported,
            flags: symbol.flags,
        }
    }
}

/// Where a line stands among the symbols of its file: imports have no byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Around {
    /// Outside of every symbol.
    Outside,
    /// Inside of this symbol, the innermost one.
    Inside(u32),
    /// On the first or last line of a symbol: in front of it, behind it or inside.
    Edge,
}

/// The place of each of `lines` among symbols given by their first and last line. What this says
/// about another file belongs to the surface, so [`surface_hash`] covers it for the imports of Zig.
pub fn around_lines(symbols: impl Iterator<Item = (u32, u32)>, lines: &[u32]) -> Vec<Around> {
    let mut found = vec![Around::Outside; lines.len()];
    if lines.is_empty() {
        return found;
    }
    let mut starts: Vec<(u32, u32, u32)> = (0_u32..)
        .zip(symbols)
        .map(|(index, (first, last))| (first, index, last))
        .collect();
    starts.sort_unstable();
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_unstable_by_key(|&at| lines[at]);
    let mut starts = starts.into_iter().peekable();
    // The symbols that began, the innermost last; one that ended holds no further line.
    let mut open: Vec<(u32, u32, u32)> = Vec::new();
    for at in order {
        let line = lines[at];
        while let Some(symbol) = starts.next_if(|&(first, _, _)| first <= line) {
            open.push(symbol);
        }
        while open.pop_if(|&mut (_, _, last)| last < line).is_some() {}
        if let Some(&(first, index, last)) = open.last() {
            found[at] = if first < line && line < last {
                Around::Inside(index)
            } else {
                Around::Edge
            };
        }
    }
    found
}

/// Everything resolution may learn about one file from another file.
pub struct Surface<'a> {
    pub symbols: Vec<SurfaceSymbol>,
    pub imports: &'a [Import],
    pub package: &'a Option<String>,
    pub manifest: &'a Option<Manifest>,
    pub source_identities: Option<&'a [SourceIdentity]>,
    pub fields: &'a [Fields],
    /// Keys of a configuration file, which scripts read through an import.
    pub config_keys: &'a [ConfigKey],
    pub coverage: Coverage,
    /// (scope, declared type) of bindings without a name: the `returns` table input.
    pub returns: Vec<(u32, &'a str)>,
    /// (name, scope) of every binding in facts order: per-file name index input.
    pub bindings: Vec<(Name, Option<u32>)>,
}

impl<'a> Surface<'a> {
    pub fn new(facts: &'a crate::domain::facts::Facts) -> Self {
        Self {
            symbols: facts.symbols.iter().map(SurfaceSymbol::from).collect(),
            imports: &facts.imports,
            package: &facts.package,
            manifest: &facts.manifest,
            source_identities: facts.source_identities.as_deref(),
            fields: &facts.fields,
            config_keys: &facts.config_keys,
            coverage: facts.coverage,
            returns: facts
                .bindings
                .iter()
                .filter_map(|binding| {
                    if binding.name.is_empty() {
                        binding
                            .scope
                            .map(|scope| (scope, binding.type_name.as_str()))
                    } else {
                        None
                    }
                })
                .collect(),
            bindings: facts
                .bindings
                .iter()
                .map(|binding| (binding.name, binding.scope))
                .collect(),
        }
    }

    pub fn source_identity(&self, kind: SourceIdentityKind, index: u32) -> Option<&str> {
        let identities = self.source_identities?;
        let position = identities
            .binary_search_by_key(&(kind, index), |item| (item.kind, item.index))
            .ok()?;
        Some(identities[position].identity.as_str())
    }
}

/// Name of the binding with what a Ruby method hands to the block of its call.
const RUBY_YIELD: &str = "yield";
/// Steps from one local to the next that lead to a result.
const MOST_STEPS: usize = 8;

/// The locals that the result of a function or its `yield` begins with: `row` of
/// `def make; row = build(1); row; end`. Who calls it reads their types.
fn handed_on(facts: &crate::domain::facts::Facts) -> FastSet<(Option<u32>, &str)> {
    let head = |type_name: &Name| -> &'static str {
        let path = type_name.as_str();
        let path = path.strip_prefix(TYPEOF_PREFIX).unwrap_or(path);
        path.split(['.', '(']).next().unwrap_or_default()
    };
    let mut handed: FastSet<(Option<u32>, &str)> = facts
        .bindings
        .iter()
        .filter(|binding| binding.name.is_empty() || binding.name == RUBY_YIELD)
        .map(|binding| (binding.scope, head(&binding.type_name)))
        .collect();
    for _ in 0..MOST_STEPS {
        let known = handed.len();
        for binding in &facts.bindings {
            if handed.contains(&(binding.scope, binding.name.as_str())) {
                handed.insert((binding.scope, head(&binding.type_name)));
            }
        }
        if handed.len() == known {
            break;
        }
    }
    handed
}

/// Content hash of everything resolution may learn about a file from another file
/// (TASK 217): surface symbols, imports, package, manifest strings, source identities,
/// fields, enum payloads, declared returns, declared and module-level bindings, the locals that
/// lead to a result, coverage, and the references other files read: supertypes,
/// implementations, contracts, `#[path]` modules and the calls in a macro body, and for Elixir the symbol around each import.
/// Symbol lines are excluded: they do not change resolution identity, and the edited file
/// itself is re-resolved. Body text, search terms and inferred local bindings are excluded by
/// construction.
pub fn surface_hash(facts: &crate::domain::facts::Facts, file_type: Option<FileType>) -> u64 {
    use std::hash::Hasher;

    let surface = Surface::new(facts);
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let text = |hasher: &mut xxhash_rust::xxh3::Xxh3, value: &str| {
        hasher.write_usize(value.len());
        hasher.write(value.as_bytes());
    };
    let text_of = |hasher: &mut xxhash_rust::xxh3::Xxh3, value: &String| text(hasher, value);
    hasher.write_u8(facts.coverage as u8);
    for symbol in &surface.symbols {
        hasher.write_u8(symbol.kind.map_or(255, |kind| kind as u8));
        text(&mut hasher, symbol.name.as_str());
        hasher.write_u32(symbol.parent.map_or(0, |parent| parent + 1));
        text(&mut hasher, symbol.owner.as_str());
        text(&mut hasher, symbol.signature.as_str());
        hasher.write_u8(u8::from(symbol.exported));
        hasher.write_u8(symbol.flags);
    }
    // Zig files read the type around a name of another file (`pub const State = Self.State;`).
    let lines: Vec<u32> = if file_type == Some(FileType::Zig) {
        surface.imports.iter().map(|import| import.line).collect()
    } else {
        Vec::new()
    };
    let symbols = surface.symbols.iter();
    let around = around_lines(symbols.map(|symbol| (symbol.line, symbol.end_line)), &lines);
    let around = around.into_iter().chain(std::iter::repeat(Around::Outside));
    for (import, around) in surface.imports.iter().zip(around) {
        hasher.write_u32(match around {
            Around::Outside => 0,
            Around::Edge => 1,
            Around::Inside(symbol) => symbol + 2,
        });
        text(&mut hasher, import.spec.as_str());
        match import.alias {
            Some(alias) => text(&mut hasher, alias.as_str()),
            None => hasher.write_u8(0xff),
        }
        hasher.write_usize(import.names.len());
        for name in &import.names {
            text(&mut hasher, name.as_str());
        }
        hasher.write_u32(import.line);
        hasher.write_u8(u8::from(import.reexport));
        hasher.write_u8(u8::from(import.type_only));
    }
    // `use Store` of Elixir means something else inside of a macro than beside it.
    if file_type == Some(FileType::Elixir) {
        import_owners(&mut hasher, facts);
    }
    match surface.package {
        Some(package) => text(&mut hasher, package),
        None => hasher.write_u8(0xff),
    }
    if let Some(manifest) = surface.manifest {
        let group = |hasher: &mut xxhash_rust::xxh3::Xxh3, values: &[String]| {
            hasher.write_usize(values.len());
            for value in values {
                text_of(hasher, value);
            }
        };
        match &manifest.module {
            Some(module) => text(&mut hasher, module),
            None => hasher.write_u8(0xff),
        }
        hasher.write_usize(manifest.deps.len());
        for (name, version) in &manifest.deps {
            text(&mut hasher, name);
            text(&mut hasher, version);
        }
        group(&mut hasher, &manifest.members);
        group(&mut hasher, &manifest.source_roots);
        group(&mut hasher, &manifest.include_dirs);
        group(&mut hasher, &manifest.entrypoints);
        group(&mut hasher, &manifest.project_links);
    }
    if let Some(identities) = surface.source_identities {
        let visible = |identity: &&SourceIdentity| {
            !matches!(
                identity.kind,
                SourceIdentityKind::PythonLocals
                    | SourceIdentityKind::CppLocals
                    | SourceIdentityKind::CallArguments
                    | SourceIdentityKind::AnonymousBodies
                    | SourceIdentityKind::CallChains
                    | SourceIdentityKind::WrittenLocals
            ) && !identity
                .identity
                .starts_with(crate::domain::facts::BLOCK_LOCAL)
        };
        hasher.write_usize(identities.iter().filter(visible).count());
        for identity in identities.iter().filter(visible) {
            hasher.write_u8(identity.kind as u8);
            hasher.write_u32(identity.index);
            text(&mut hasher, &identity.identity);
        }
    }
    for fields in surface.fields {
        hasher.write_u32(fields.owner);
        hasher.write_usize(fields.names.len());
        for name in &fields.names {
            text(&mut hasher, &name.token());
        }
        for kind in &fields.types {
            text(&mut hasher, kind);
        }
    }
    for key in surface.config_keys {
        text(&mut hasher, &key.path);
    }
    for (scope, type_name) in &surface.returns {
        hasher.write_u32(*scope);
        text(&mut hasher, type_name);
    }
    for field in &facts.variant_fields {
        hasher.write_u32(field.owner);
        text(&mut hasher, field.variant.as_str());
        hasher.write_u32(field.index);
        text(&mut hasher, &field.type_name);
    }
    let handed = handed_on(facts);
    for binding in &facts.bindings {
        if binding.declared
            || binding.scope.is_none()
            || binding.name == RUBY_YIELD
            || binding.name.starts_with('@')
            || handed.contains(&(binding.scope, binding.name.as_str()))
        {
            hasher.write_u32(binding.scope.map_or(0, |scope| scope + 1));
            text(&mut hasher, binding.name.as_str());
            text(&mut hasher, binding.type_name.as_str());
        }
    }
    for reference in &facts.refs {
        let visible = match reference.kind {
            RefKind::Inherit
            | RefKind::Implement
            | RefKind::ImplementLiteral
            | RefKind::Contract => true,
            RefKind::Path => reference
                .qualifier
                .as_deref()
                .and_then(rust_module_path_ref_context)
                .is_some(),
            RefKind::Call => reference
                .scope
                .and_then(|scope| facts.symbols.get(scope as usize))
                .is_some_and(|symbol| symbol.kind() == SymKind::Macro),
            _ => false,
        };
        if visible {
            hasher.write_u8(reference.kind as u8);
            hasher.write_u32(reference.scope.map_or(0, |scope| scope + 1));
            hasher.write_u8(reference.arity);
            text(&mut hasher, reference.name.as_str());
            match reference.qualifier {
                Some(qualifier) => text(&mut hasher, qualifier.as_str()),
                None => hasher.write_u8(0xff),
            }
        }
    }
    // `impl Builder<Full>` decides which `Builder::<Full>::new()` of another file it answers.
    for (_, owner, argument) in super::rust::impl_headers(&facts.refs) {
        if let Some(argument) = argument {
            text(&mut hasher, owner.as_str());
            text(&mut hasher, argument.as_str());
        }
    }
    hasher.finish()
}

/// The symbol around each import, for languages where another file reads it from the lines.
fn import_owners(hasher: &mut xxhash_rust::xxh3::Xxh3, facts: &crate::domain::facts::Facts) {
    use std::hash::Hasher;

    for import in &facts.imports {
        let owner = super::enclosing_item(facts, import.line);
        hasher.write_u32(owner.map_or(0, |owner| owner + 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::facts::{Facts, Ref, Symbol};

    fn symbol(name: &str, signature: &str, line: u32) -> Symbol {
        Symbol {
            kind: Some(SymKind::Fn),
            name: Name::new(name),
            parent: None,
            owner: Name::new(""),
            line,
            end_line: line,
            signature: Name::new(signature),
            doc: Box::default(),
            terms: Box::default(),
            exported: true,
            flags: 0,
        }
    }

    fn base() -> Facts {
        Facts {
            symbols: vec![symbol("run", "fn run()", 3)],
            ..Facts::default()
        }
    }

    #[test]
    fn body_only_edits_keep_the_surface_hash() {
        let mut edited = base();
        edited.symbols[0].line = 40;
        edited.symbols[0].end_line = 41;
        edited.symbols[0].terms = "other words".into();
        edited.symbols[0].doc = "changed".into();
        assert_eq!(surface_hash(&base(), None), surface_hash(&edited, None));
    }

    /// `use` in a macro and behind it: only the end of the macro moves.
    #[test]
    fn the_symbol_around_an_import_changes_the_hash_of_elixir() {
        let ending = |end_line: u32, file_type: FileType| {
            let mut facts = base();
            facts.symbols[0].end_line = end_line;
            facts.imports.push(crate::domain::facts::Import {
                spec: Name::new("Shop.Base"),
                line: 6,
                reexport: true,
                ..crate::domain::facts::Import::default()
            });
            surface_hash(&facts, Some(file_type))
        };
        assert_ne!(ending(5, FileType::Elixir), ending(7, FileType::Elixir));
        assert_eq!(ending(7, FileType::Elixir), ending(8, FileType::Elixir));
        assert_eq!(ending(5, FileType::Rust), ending(7, FileType::Rust));
    }

    /// `};` moves above `pub const State = other.State;`: the name leaves its type.
    #[test]
    fn an_import_that_leaves_its_symbol_changes_the_hash() {
        let with_end = |end_line: u32| {
            let mut facts = base();
            facts.symbols[0].end_line = end_line;
            facts.imports.push(crate::domain::facts::Import {
                spec: "other".into(),
                names: vec!["State".into()],
                line: 5,
                ..Default::default()
            });
            surface_hash(&facts, Some(FileType::Zig))
        };
        assert_eq!(with_end(7), with_end(9));
        assert_ne!(with_end(7), with_end(5));
        assert_ne!(with_end(5), with_end(4));
        let symbols = [(1, 9), (3, 6), (4, 4), (7, 8)];
        assert_eq!(
            around_lines(symbols.into_iter(), &[10, 5, 2, 4, 6, 7, 1, 2]),
            [
                Around::Outside,
                Around::Inside(1),
                Around::Inside(0),
                Around::Edge,
                Around::Edge,
                Around::Edge,
                Around::Edge,
                Around::Inside(0),
            ]
        );
        assert_eq!(around_lines([].into_iter(), &[1]), [Around::Outside]);
    }

    #[test]
    fn surface_changes_change_the_hash() {
        let mut signature = base();
        signature.symbols[0].signature = Name::new("fn run(x: u32)");
        assert_ne!(surface_hash(&base(), None), surface_hash(&signature, None));

        let mut imported = base();
        imported.imports.push(crate::domain::facts::Import {
            spec: Name::new("helper"),
            alias: None,
            names: vec![Name::new("build")],
            line: 1,
            reexport: false,
            type_only: false,
        });
        assert_ne!(surface_hash(&base(), None), surface_hash(&imported, None));

        let mut implemented = base();
        implemented.refs.push(Ref {
            kind: RefKind::Implement,
            scope: Some(0),
            name: Name::new("Worker"),
            qualifier: None,
            line: 9,
            byte: 0,
            arity: 0,
        });
        assert_ne!(
            surface_hash(&base(), None),
            surface_hash(&implemented, None)
        );

        let header = |argument: &str| {
            let mut facts = base();
            facts.refs = [(5, "Builder"), (13, argument)]
                .map(|(byte, name)| Ref {
                    kind: RefKind::Type,
                    scope: None,
                    name: Name::new(name),
                    qualifier: None,
                    line: 9,
                    byte,
                    arity: 0,
                })
                .to_vec();
            surface_hash(&facts, None)
        };
        assert_ne!(header("Empty"), header("Full"));
    }
}
