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

/// Content hash of everything resolution may learn about a file from another file
/// (TASK 217 tier 1): surface symbols, imports, package, manifest strings, source
/// identities, fields, declared returns, coverage and the implement/contract
/// references that feed implementation pairing. Symbol lines are excluded: they do
/// not change resolution identity, and the edited file itself is re-resolved.
/// Body text, search terms and local bindings are excluded by construction.
pub fn surface_hash(facts: &crate::domain::facts::Facts) -> u64 {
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
    for import in surface.imports {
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
        hasher.write_usize(identities.len());
        for identity in identities {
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
    for (scope, type_name) in &surface.returns {
        hasher.write_u32(*scope);
        text(&mut hasher, type_name);
    }
    for reference in &facts.refs {
        if matches!(
            reference.kind,
            crate::domain::facts::RefKind::Implement
                | crate::domain::facts::RefKind::ImplementLiteral
                | crate::domain::facts::RefKind::Contract
        ) {
            hasher.write_u8(reference.kind as u8);
            hasher.write_u32(reference.scope.map_or(0, |scope| scope + 1));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::facts::{Facts, Ref, RefKind, Symbol};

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
        assert_eq!(surface_hash(&base()), surface_hash(&edited));
    }

    #[test]
    fn surface_changes_change_the_hash() {
        let mut signature = base();
        signature.symbols[0].signature = Name::new("fn run(x: u32)");
        assert_ne!(surface_hash(&base()), surface_hash(&signature));

        let mut imported = base();
        imported.imports.push(crate::domain::facts::Import {
            spec: Name::new("helper"),
            alias: None,
            names: vec![Name::new("build")],
            line: 1,
            reexport: false,
            type_only: false,
        });
        assert_ne!(surface_hash(&base()), surface_hash(&imported));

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
        assert_ne!(surface_hash(&base()), surface_hash(&implemented));

        let header = |argument: &str| {
            let mut facts = base();
            facts.refs = ["Builder", argument]
                .map(|name| Ref {
                    kind: RefKind::Type,
                    scope: None,
                    name: Name::new(name),
                    qualifier: None,
                    line: 9,
                    byte: 0,
                    arity: 0,
                })
                .to_vec();
            surface_hash(&facts)
        };
        assert_ne!(header("Empty"), header("Full"));
    }
}
