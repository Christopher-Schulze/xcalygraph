//! Java receivers without a written type: the body of an enum constant or anonymous class, and
//! constants (`YEAR.check(1)`).

use super::{Imports, Index, NONE, Outcome, Targets};
use crate::domain::facts::{self, Ref, RefKind, SymKind};
use crate::domain::graph::Confidence;

impl Index<'_> {
    /// `range()` inside `DAY { int range() {} int size() { return range(); } }` or an anonymous
    /// class: the body around the call declares the method. Bodies have no symbol of their own, so
    /// their methods hang on the constant or on the method around them.
    pub(super) fn body_member(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        if !matches!(reference.qualifier.as_deref(), None | Some("this")) {
            return None;
        }
        let mut method = reference.scope? + self.base[file as usize];
        loop {
            let owner = self.symbols[method as usize].parent;
            if owner == NONE || self.symbols[owner as usize].kind.is_type() {
                return None;
            }
            let members: Vec<u32> = self
                .by_name
                .get(reference.name.as_str())
                .into_iter()
                .flatten()
                .copied()
                .filter(|&member| {
                    let symbol = &self.symbols[member as usize];
                    symbol.parent == owner
                        && symbol.kind == SymKind::Method
                        && self.takes(member, reference.arity)
                })
                .collect();
            if !members.is_empty() {
                // Two anonymous classes of one method are not told apart.
                let constant = self.symbols[owner as usize].kind == SymKind::Const;
                let sure = members.len() == 1
                    && (constant
                        || self
                            .enclosing_members(file, reference.scope, &reference.name)
                            .is_empty());
                let confidence = if sure {
                    Confidence::Exact
                } else {
                    Confidence::Inferred
                };
                let targets: Targets = members
                    .into_iter()
                    .map(|member| (member, confidence))
                    .collect();
                return Some(Outcome::Targets(targets, confidence));
            }
            method = owner;
        }
    }

    /// The members of the class that a constant holds: `YEAR.check(1)`, `Field.YEAR.check(1)`.
    pub(super) fn constant_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Outcome> {
        let constant = reference.qualifier.as_deref()?;
        let class = self.constant_class(file, imports, reference, constant)?;
        let mut members = self.members(class, &reference.name);
        members.retain(|&mut member| self.takes(member, reference.arity));
        if members.is_empty() {
            return None;
        }
        let confidence = if members.len() == 1 {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        let targets: Targets = members
            .into_iter()
            .map(|member| (member, confidence))
            .collect();
        Some(Outcome::Targets(targets, confidence))
    }

    /// The class of the constant `path`: its enum, or the type it is declared with.
    pub(super) fn constant_class(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        path: &str,
    ) -> Option<u32> {
        let (qualifier, name) = match path.rsplit_once('.') {
            Some((qualifier, name)) => (Some(qualifier), name),
            None => (None, path),
        };
        let upper = |ch: char| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_';
        if !name.chars().all(upper) || !name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            return None;
        }
        if qualifier.is_none()
            && self
                .binding(file, reference.scope, name, reference.line, reference.byte)
                .is_some()
        {
            return None;
        }
        let read = Ref {
            kind: RefKind::Value,
            name: name.into(),
            qualifier: qualifier.map(Into::into),
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
            arity: facts::NO_ARITY,
        };
        let Outcome::Targets(targets, Confidence::Exact) = self.resolve_ref(file, imports, &read)
        else {
            return None;
        };
        let [(constant, _)] = targets.as_slice() else {
            return None;
        };
        let symbol = self.symbols.get(*constant as usize)?;
        if symbol.kind != SymKind::Const || symbol.parent == NONE {
            return None;
        }
        match self.field_types.get(&(symbol.parent, name)) {
            Some(declared) => {
                let scope = symbol.parent - self.base[symbol.file as usize];
                let (types, _) = self.resolve_type(symbol.file, None, Some(scope), declared)?;
                match types.as_slice() {
                    [only] => Some(*only),
                    _ => None,
                }
            }
            None => (self.symbols[symbol.parent as usize].kind == SymKind::Enum)
                .then_some(symbol.parent),
        }
    }
}
