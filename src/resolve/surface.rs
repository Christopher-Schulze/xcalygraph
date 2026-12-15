//! Per-file surface (TASK 217): exactly what resolution may read about other files.
//! A file's own resolution reads its full facts; every other file is visible only
//! through this projection, so local data (references, bindings beyond declared
//! returns, search text, envs, texts) cannot leak across files.

use crate::domain::facts::{
    Coverage, Fields, Import, Manifest, SourceIdentity, SourceIdentityKind, SymKind, Symbol,
};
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

/// Everything resolution may learn about one file from another file.
pub struct Surface<'a> {
    pub symbols: Vec<SurfaceSymbol>,
    pub imports: &'a [Import],
    pub package: &'a Option<String>,
    pub manifest: &'a Option<Manifest>,
    pub source_identities: Option<&'a [SourceIdentity]>,
    pub fields: &'a [Fields],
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
