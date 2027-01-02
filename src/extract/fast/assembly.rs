//! Turn token-reader records into engine-compatible facts. Names use source byte ranges
//! because PHP and the other readers do not share token indices or token types.

use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_BYTE, Ref,
    RefKind, SymKind, Symbol,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

pub(super) struct RawDef {
    pub start: usize,
    pub end: usize,
    pub name: std::ops::Range<u32>,
    pub kind: SymKind,
    pub body: Option<usize>,
    pub doc: String,
}

pub(super) struct RawRef<'a> {
    pub byte: usize,
    pub kind: RefKind,
    pub name: &'a str,
    pub qualifier: Option<String>,
    pub arity: u8,
}

pub(super) struct RawBinding<'a> {
    pub position: usize,
    pub name: &'a str,
    pub type_name: String,
    pub declared: bool,
}

pub(super) struct RawField<'a> {
    pub position: usize,
    pub name: &'a str,
    pub type_name: String,
}

pub(super) struct Assembly<'a> {
    pub language: FileType,
    pub text: &'a str,
    pub path: &'a str,
    pub hooks: &'a Hooks,
    pub line_starts: &'a [usize],
    pub doc: String,
    pub package: Option<String>,
    pub defs: Vec<RawDef>,
    pub emitted: Vec<RawRef<'a>>,
    pub bindings: Vec<RawBinding<'a>>,
    pub returns: Vec<(usize, String)>,
    pub fields: Vec<RawField<'a>>,
    pub envs: Vec<(usize, &'a str)>,
    pub imports: Vec<Import>,
}

impl Assembly<'_> {
    /// The strongest kind wins when several forms name the same place.
    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    /// One line up to the body, as the engine cuts it.
    fn signature(&self, def: &RawDef, name: &str, kind: SymKind) -> String {
        let whole = self.text.get(def.start..def.end).unwrap_or_default();
        let raw = match def.body {
            Some(body) => self.text.get(def.start..body).unwrap_or_default(),
            None => engine::first_header(whole),
        };
        let header = engine::tidy_brackets(&facts::normalize_space(raw));
        let header = header
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        let prefix = (self.hooks.signature_prefix)(kind, whole);
        let written = format!("{prefix}{header}");
        let compact = engine::compact_parameters(&written, name, 160);
        facts::clip(&compact, 160)
    }

    pub fn assemble(mut self) -> Parsed {
        let line_at = |byte: usize| self.line_starts.partition_point(|&start| start <= byte) as u32;
        let mut defs = std::mem::take(&mut self.defs);
        defs.sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let mut parents: Vec<Option<usize>> = Vec::with_capacity(defs.len());
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while stack.last().is_some_and(|&top| ranges[top].1 <= def.start) {
                stack.pop();
            }
            parents.push(stack.last().copied());
            stack.push(index);
        }
        let scope_of = |position: usize| -> Option<u32> {
            let after = ranges.partition_point(|&(start, _)| start <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if position < ranges[candidate].1 {
                    return u32::try_from(candidate).ok();
                }
                candidate = parents[candidate]?;
            }
        };
        let context = FileContext {
            path: self.path,
            package: match self.language {
                FileType::Groovy | FileType::Scala => self.package.as_deref(),
                _ => None,
            },
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        let mut functions = FastSet::default();
        for (index, def) in defs.into_iter().enumerate() {
            let parent = parents[index];
            let in_type = parent.is_some_and(|parent| symbols[parent].kind().is_type());
            let kind = if def.kind == SymKind::Fn && in_type {
                SymKind::Method
            } else {
                def.kind
            };
            let owner = match parent {
                Some(parent) if kind == SymKind::Method && in_type => symbols[parent].name,
                _ => Name::default(),
            };
            let name = self
                .text
                .get(def.name.start as usize..def.name.end as usize)
                .unwrap_or_default();
            if kind == SymKind::Fn {
                functions.insert(name);
            }
            let inherited = parent.map_or(0, |parent| symbols[parent].flags & facts::FLAG_TEST);
            let definition = Definition {
                node_kind: "",
                kind,
                name,
                text: self.text.get(def.start..def.end).unwrap_or_default(),
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|parent| (symbols[parent].kind(), symbols[parent].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context) | inherited;
            let line = if def.kind == SymKind::Alias
                && matches!(self.language, FileType::Dart | FileType::Scala)
            {
                def.name.start as usize
            } else {
                def.start
            };
            symbols.push(Symbol {
                kind: Some(kind),
                name: name.into(),
                parent: parent.and_then(|parent| u32::try_from(parent).ok()),
                owner,
                line: line_at(line),
                end_line: line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.signature(&def, name, kind).into(),
                doc: def.doc.into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let mut emitted = self.emitted;
        emitted.sort_by_key(|raw| raw.byte);
        // Stable input order makes the last reference win a tie at the same byte.
        emitted.dedup_by(|later, earlier| {
            if later.byte != earlier.byte {
                return false;
            }
            if Self::priority(later.kind) >= Self::priority(earlier.kind) {
                std::mem::swap(later, earlier);
            }
            true
        });
        let mut refs: Vec<Ref> = emitted
            .into_iter()
            .filter(|raw| {
                raw.qualifier.is_some()
                    || !(self.hooks.builtin)(raw.name)
                    || functions.contains(raw.name)
            })
            .map(|raw| Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(Name::from),
                scope: scope_of(raw.byte),
                line: line_at(raw.byte),
                byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                arity: raw.arity,
            })
            .collect();
        refs.sort_by(crate::extract::order::reference);
        let mut bindings: Vec<Binding> =
            Vec::with_capacity(self.bindings.len() + self.returns.len());
        for raw in self.bindings {
            if raw.type_name.is_empty() {
                continue;
            }
            bindings.push(Binding {
                scope: scope_of(raw.position),
                name: raw.name.into(),
                type_name: raw.type_name.into(),
                line: line_at(raw.position),
                visibility: None,
                value_byte: u32::try_from(raw.position).unwrap_or(NO_BYTE),
                declared: raw.declared,
            });
        }
        for (position, type_name) in self.returns {
            // A result without a type name stays, unlike a variable without one.
            let Some(scope) = scope_of(position) else {
                continue;
            };
            bindings.push(Binding {
                scope: Some(scope),
                name: Name::default(),
                type_name: type_name.into(),
                line: symbols[scope as usize].line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
        }
        bindings.sort_by(crate::extract::order::binding_without_visibility);
        bindings.dedup();
        let mut raw_fields = self.fields;
        raw_fields.sort_by_key(|field| field.position);
        let mut fields: Vec<Fields> = Vec::new();
        for field in raw_fields {
            if self.language == FileType::Dart {
                if let Some(owner) = scope_of(field.position) {
                    fields.push(Fields {
                        owner,
                        names: vec![FieldName::Text(field.name.to_owned())],
                        types: vec![field.type_name],
                    });
                }
                continue;
            }
            // A constant may have its own definition. A promoted PHP parameter
            // belongs to the constructor's class. Group both by enclosing type.
            let mut owner = scope_of(field.position);
            while let Some(inner) = owner
                && !symbols[inner as usize].kind().is_type()
            {
                owner = symbols[inner as usize].parent;
            }
            let Some(owner) = owner else { continue };
            let name = FieldName::Text(field.name.to_owned());
            match fields.iter_mut().rfind(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(name);
                    group.types.push(field.type_name);
                }
                None => fields.push(Fields {
                    owner,
                    names: vec![name],
                    types: vec![field.type_name],
                }),
            }
        }
        let mut envs: Vec<EnvRead> = self
            .envs
            .into_iter()
            .filter(|(_, name)| self.language == FileType::Php || !name.is_empty())
            .map(|(position, name)| EnvRead {
                name: name.to_owned(),
                scope: scope_of(position),
                line: line_at(position),
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(crate::extract::order::environment);
        let mut imports = self.imports;
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
                doc: self.doc,
                package: self.package,
                symbols,
                imports,
                refs,
                bindings,
                envs,
                fields,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}
