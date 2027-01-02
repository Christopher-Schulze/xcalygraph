//! Shared function items let the extractors reuse one sort instantiation per ordering.
//! Keep the binding tie breakers distinct. A stable sort preserves discovery order on ties.

use crate::domain::facts::{Binding, EnvRead, Import, Ref, SourceIdentity, SourceIdentityKind};
use std::cmp::Ordering;

pub(super) fn identity_key(item: &SourceIdentity) -> (SourceIdentityKind, u32) {
    (item.kind, item.index)
}

pub(super) fn binding_line(binding: &Binding) -> u32 {
    binding.line
}

pub(super) fn environment(a: &EnvRead, b: &EnvRead) -> Ordering {
    (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
}

pub(super) fn import(a: &Import, b: &Import) -> Ordering {
    (a.line, &a.spec, &a.names, &a.alias, a.reexport, a.type_only).cmp(&(
        b.line,
        &b.spec,
        &b.names,
        &b.alias,
        b.reexport,
        b.type_only,
    ))
}

pub(super) fn reference(a: &Ref, b: &Ref) -> Ordering {
    (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
        b.line,
        &b.name,
        b.kind,
        &b.qualifier,
        b.scope,
        b.byte,
    ))
}

pub(super) fn binding(a: &Binding, b: &Binding) -> Ordering {
    (
        a.line,
        &a.name,
        &a.type_name,
        a.scope,
        a.visibility.as_ref().map(|range| (range.start, range.end)),
        a.value_byte,
        a.declared,
    )
        .cmp(&(
            b.line,
            &b.name,
            &b.type_name,
            b.scope,
            b.visibility.as_ref().map(|range| (range.start, range.end)),
            b.value_byte,
            b.declared,
        ))
}

#[cfg(any(
    feature = "lang-c",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-groovy",
    feature = "lang-php",
    feature = "lang-scala",
    feature = "lang-zig"
))]
pub(super) fn binding_without_visibility(a: &Binding, b: &Binding) -> Ordering {
    (
        a.line,
        &a.name,
        &a.type_name,
        a.scope,
        a.value_byte,
        a.declared,
    )
        .cmp(&(
            b.line,
            &b.name,
            &b.type_name,
            b.scope,
            b.value_byte,
            b.declared,
        ))
}

#[cfg(any(
    feature = "lang-fortran",
    feature = "lang-julia",
    feature = "lang-pascal",
    feature = "lang-r",
    feature = "lang-solidity",
    feature = "lang-vbnet"
))]
pub(super) fn binding_by_value(a: &Binding, b: &Binding) -> Ordering {
    (a.line, &a.name, &a.type_name, a.scope, a.value_byte).cmp(&(
        b.line,
        &b.name,
        &b.type_name,
        b.scope,
        b.value_byte,
    ))
}
