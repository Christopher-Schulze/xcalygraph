//! Uses that a walk over the syntax tree finds beside the queries of a grammar.

use super::engine::Parsed;
use crate::domain::facts::{NO_ARITY, Ref, RefKind};
use crate::domain::hash::FastSet;

pub(super) struct Found {
    pub byte: u32,
    pub name: String,
    pub qualifier: Option<String>,
    pub kind: RefKind,
}

/// Adds the uses at places where no call or value is known yet, in the innermost definition around
/// them, and restores the order of the references.
pub(super) fn add(text: &str, mut found: Vec<Found>, parsed: &mut Parsed) {
    let known: FastSet<u32> = parsed
        .facts
        .refs
        .iter()
        .filter(|reference| matches!(reference.kind, RefKind::Call | RefKind::Value))
        .map(|reference| reference.byte)
        .collect();
    let mut line_starts = vec![0usize];
    line_starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    // Definitions nest, so those around a place are a stack while the places go up.
    let mut spans: Vec<(usize, usize, u32)> = parsed
        .spans
        .iter()
        .enumerate()
        .map(|(at, span)| (span.0, span.1, at as u32))
        .collect();
    spans.sort_unstable_by_key(|&(start, end, _)| (start, std::cmp::Reverse(end)));
    let mut spans = spans.into_iter().peekable();
    let mut around: Vec<(usize, u32)> = Vec::new();
    found.sort_by_key(|used| used.byte);
    found.dedup_by_key(|used| used.byte);
    let before = parsed.facts.refs.len();
    for used in found {
        if known.contains(&used.byte) {
            continue;
        }
        let byte = used.byte as usize;
        while let Some((_, end, at)) = spans.next_if(|&(start, ..)| start <= byte) {
            around.push((end, at));
        }
        around.retain(|&(end, _)| end > byte);
        parsed.facts.refs.push(Ref {
            kind: used.kind,
            name: used.name.as_str().into(),
            qualifier: used.qualifier.map(|qualifier| qualifier.as_str().into()),
            scope: around.last().map(|&(_, at)| at),
            line: line_starts.partition_point(|&start| start <= byte) as u32,
            byte: used.byte,
            arity: NO_ARITY,
        });
    }
    if parsed.facts.refs.len() > before {
        parsed.facts.refs.sort_by(|a, b| {
            (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
                b.line,
                &b.name,
                b.kind,
                &b.qualifier,
                b.scope,
                b.byte,
            ))
        });
    }
}
