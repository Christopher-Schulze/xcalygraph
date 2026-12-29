//! Java receivers without a written type: the body of an enum constant or anonymous class, and
//! constants (`YEAR.check(1)`).

use super::{Ids, Imports, Index, NONE, Outcome, Targets};
use crate::domain::facts::{self, Ref, RefKind, SourceIdentityKind, SymKind};
use crate::domain::graph::Confidence;

/// The body of an anonymous class, the class behind `new` and the body around it.
pub(super) struct Body<'t> {
    around: Option<usize>,
    bytes: std::ops::Range<u32>,
    lines: std::ops::RangeInclusive<u32>,
    class: &'t str,
}

impl<'t> Body<'t> {
    fn read(line: &'t str) -> Option<Self> {
        let mut parts = line.split('\t');
        let mut number = || parts.next()?.parse::<u32>().ok();
        let (start, end, first, last) = (number()?, number()?, number()?, number()?);
        Some(Self {
            around: None,
            bytes: start..end,
            lines: first..=last,
            class: parts.next()?,
        })
    }

    fn holds(&self, other: &Self) -> bool {
        self.bytes.start < other.bytes.start && other.bytes.end <= self.bytes.end
    }
}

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

    /// The bodies of the anonymous classes of a file in the order of their places.
    pub(super) fn anonymous_bodies(&self, file: u32) -> Vec<Body<'_>> {
        let lines = self
            .facts(file)
            .and_then(|facts| facts.source_identity(SourceIdentityKind::AnonymousBodies, 0));
        let mut bodies: Vec<Body<'_>> = lines
            .into_iter()
            .flat_map(str::lines)
            .filter_map(Body::read)
            .collect();
        bodies.sort_unstable_by_key(|body| body.bytes.start);
        let mut open: Vec<usize> = Vec::new();
        for at in 0..bodies.len() {
            while open
                .last()
                .is_some_and(|&last| !bodies[last].holds(&bodies[at]))
            {
                open.pop();
            }
            bodies[at].around = open.last().copied();
            open.push(at);
        }
        bodies
    }

    /// The classes behind `new` whose bodies are around a place, the innermost first.
    pub(super) fn body_classes(&self, file: u32, byte: u32) -> Vec<&str> {
        let bodies = self.anonymous_bodies(file);
        let before = bodies.partition_point(|body| body.bytes.start <= byte);
        std::iter::successors(before.checked_sub(1), |&at| bodies[at].around)
            .map(|at| &bodies[at])
            .filter(|body| body.bytes.contains(&byte))
            .map(|body| body.class)
            .collect()
    }

    /// `bind(A.class)` inside `new Module() { void configure() { bind(A.class); } }`: the innermost
    /// body with a method of the name counts, its own before those of the class behind `new`.
    pub(super) fn anonymous_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        bodies: &[Body<'_>],
    ) -> Option<Outcome> {
        let inherited = match reference.qualifier.as_deref() {
            None | Some("this") => false,
            Some("super") => true,
            _ => return None,
        };
        let before = bodies.partition_point(|body| body.bytes.start <= reference.byte);
        let around = |at: &usize| bodies[*at].around;
        std::iter::successors(before.checked_sub(1), around).find_map(|at| {
            let body = &bodies[at];
            if !body.bytes.contains(&reference.byte) {
                return None;
            }
            let own = |&member: &u32| {
                let symbol = &self.symbols[member as usize];
                symbol.file == file
                    && symbol.kind == SymKind::Method
                    && body.lines.contains(&symbol.line)
                    && !bodies
                        .iter()
                        .any(|other| body.holds(other) && other.lines.contains(&symbol.line))
            };
            let named = self.by_name.get(reference.name.as_str());
            let mut members: Ids = named.into_iter().flatten().copied().filter(own).collect();
            let mut confidence = Confidence::Exact;
            if inherited || members.is_empty() {
                let (types, known) =
                    self.resolve_type(file, Some(imports), reference.scope, body.class)?;
                let [class] = types.as_slice() else {
                    return None;
                };
                members = self.members(*class, &reference.name);
                confidence = known;
            }
            if members.is_empty() {
                return None;
            }
            let (members, overload) = self.overloads(&members, reference.arity);
            let confidence = confidence.max(overload);
            let targets: Targets = members.iter().map(|&member| (member, confidence)).collect();
            Some(Outcome::Targets(targets, confidence))
        })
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
            // `ROWS` of `static final Row[] ROWS` is no `Row`.
            Some(declared) if declared.ends_with("[]") => None,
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
