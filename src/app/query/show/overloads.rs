//! One card for all overloads of a name: `show Logger.Write` asks for the method, not for one of
//! its thirteen signatures.

use std::collections::HashSet;

use super::super::output::{Value, Writer};
use super::super::{Filter, Index, Node};
use super::{
    EdgeDisplay, INCOMING, OUTGOING, SECTION_LINES, ShowOptions, TestLink, matching_edges, rank_of,
    tests_of, write_edge, write_tests,
};

/// The overloads with their signatures, then who uses any of them, what they use and their tests.
/// `m:204` behind a caller is the line of the overload that it uses.
pub fn render(
    index: &Index,
    filter: &Filter,
    overloads: &[u32],
    options: &ShowOptions<'_>,
) -> String {
    let mut writer = Writer::new(options.json, options.budget);
    writer.read_sources(options.root);
    let cap = if options.all {
        usize::MAX
    } else {
        SECTION_LINES
    };
    let first = overloads[0];
    let label = index.short_label(first);
    let count = overloads.len();
    writer.line(
        &format!("{label}: {count} overloads"),
        &[
            ("t", Value::Str("overloads")),
            ("name", Value::Str(&label)),
            ("count", Value::Int(count as u64)),
        ],
    );
    for (shown, &overload) in overloads.iter().enumerate() {
        if shown >= cap.saturating_mul(2) {
            writer.skip(count - shown);
            break;
        }
        let Node::Symbol(symbol) = index.node(overload) else {
            continue;
        };
        let path = index.path_of(overload);
        writer.location_line(
            &format!("m {}", index.summary(symbol)),
            path,
            symbol.line,
            "",
            &[
                ("t", Value::Str("sym")),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(symbol.line))),
                ("end", Value::Int(u64::from(symbol.end_line))),
                ("kind", Value::Str(symbol.kind().id())),
                ("name", Value::Str(&index.qualified(symbol))),
                ("sig", Value::Str(index.string(symbol.signature))),
            ],
        );
    }
    let own: HashSet<u32> = overloads.iter().copied().collect();
    let mut unused = true;
    let mut found = Vec::new();
    for (marker, relation, kinds) in [
        ("<", "in", INCOMING.as_slice()),
        (">", "out", OUTGOING.as_slice()),
    ] {
        found.clear();
        for &overload in overloads {
            let list = if marker == "<" {
                index.derived.incoming(overload)
            } else {
                index.derived.outgoing(overload)
            };
            for edge in matching_edges(index, filter, list, kinds) {
                if !own.contains(&edge.node) {
                    found.push((edge, overload));
                }
            }
        }
        if marker == "<" {
            unused = found.is_empty();
        }
        found.sort_by(|(a, _), (b, _)| {
            (super::kind_order(a.kind()).cmp(&super::kind_order(b.kind())))
                .then(b.is_exact().cmp(&a.is_exact()))
                .then(rank_of(index, b.node).total_cmp(&rank_of(index, a.node)))
                .then(a.node.cmp(&b.node))
                .then(a.line.cmp(&b.line))
        });
        // A caller stands once for each overload that it uses.
        let mut seen = HashSet::new();
        found.retain(|&(edge, overload)| {
            let part = if marker == "<" { overload } else { 0 };
            seen.insert((index.derived.interface_canonical(edge.node), part))
        });
        for (shown, &(edge, overload)) in found.iter().enumerate() {
            if shown >= cap {
                writer.skip(found.len() - shown);
                break;
            }
            write_edge(
                index,
                &mut writer,
                edge,
                EdgeDisplay {
                    marker,
                    relation,
                    depth: 1,
                    indent: 0,
                    used: (marker == "<").then_some(overload),
                    exact: edge.is_exact(),
                    overload: (marker == "<").then(|| index.line_of(overload)),
                },
            );
        }
    }
    let mut seen = HashSet::new();
    let tests: Vec<TestLink<'_>> = overloads
        .iter()
        .flat_map(|&overload| tests_of(index, filter, overload))
        .filter(|test| !own.contains(&test.edge.node) && seen.insert(test.edge.node))
        .collect();
    write_tests(index, &mut writer, &tests, cap, 0);
    if unused && tests.is_empty() {
        let own = overloads.iter().copied();
        super::super::write_inbound_note(index, filter, &mut writer, own, false);
    }
    writer.finish()
}
