//! `path`: shortest dependency path between two nodes (`docs/documentation.md`, Query semantics).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::output::{Value, Writer};
use super::show;
use super::{Filter, Index};
use crate::domain::graph::EdgeKind;
use crate::infra::store::derived::EdgeRecord;

const KINDS: [EdgeKind; 7] = [
    EdgeKind::Calls,
    EdgeKind::Uses,
    EdgeKind::Inherits,
    EdgeKind::Implements,
    EdgeKind::Imports,
    EdgeKind::Embeds,
    EdgeKind::Runs,
];

/// Relations that lead on but connect nothing backwards: two users of one test or one table have
/// nothing to do with each other.
const FORWARD: [EdgeKind; 3] = [EdgeKind::Tests, EdgeKind::Queries, EdgeKind::Writes];

/// One hop of a path: the node reached, whether the hop ran against edge direction and whether
/// it is proven (an exact edge taken in its own direction). The first hop is the start node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hop {
    pub node: u32,
    pub reversed: bool,
    pub exact: bool,
    /// Paths of this length from the start to this node.
    pub ways: u32,
}

/// The question of a path: its ends and the nodes it must not pass.
pub struct Ends {
    /// All overloads of a name.
    pub from: Vec<u32>,
    pub to: Vec<u32>,
    pub without: Vec<u32>,
}

/// Shortest path from `from` to `to` that passes no node of `without`; among equally short paths the one with the fewest
/// inferred hops, ties broken by adjacency order. Breadth-first by layers, so every
/// predecessor of a layer is known before the layer is expanded.
pub fn shortest(
    index: &Index,
    filter: &Filter,
    from: &[u32],
    to: &[u32],
    without: &[u32],
    undirected: bool,
) -> Option<Vec<Hop>> {
    let canonical = |node: u32| index.derived.interface_canonical(node);
    // The node as it was asked for.
    let requested = |asked: &[u32], node: u32| {
        let same = asked
            .iter()
            .copied()
            .find(|&other| canonical(other) == node);
        same.unwrap_or(node)
    };
    let starts: Vec<u32> = from.iter().map(|&node| canonical(node)).collect();
    let goals: Vec<u32> = to.iter().map(|&node| canonical(node)).collect();
    let left_out: Vec<u32> = without
        .iter()
        .map(|&node| index.derived.interface_canonical(node))
        .collect();
    // node -> (inferred hops so far, predecessor, reversed, exact)
    let mut best: HashMap<u32, (u32, u32, bool, bool)> = HashMap::new();
    best.extend(starts.iter().map(|&start| (start, (0, start, false, true))));
    let mut ways: HashMap<u32, u32> = starts.iter().map(|&start| (start, 1)).collect();
    // Two relations of one pair are one step.
    let mut stepped: HashSet<(u32, u32)> = HashSet::new();
    let mut layer = starts.clone();
    while !layer.is_empty() && !goals.iter().any(|goal| best.contains_key(goal)) {
        let mut next: Vec<u32> = Vec::new();
        let mut found: HashMap<u32, (u32, u32, bool, bool)> = HashMap::new();
        for &node in &layer {
            let inferred_so_far = best[&node].0;
            let parts = || {
                index
                    .derived
                    .interface_parts(node)
                    .filter(|&part| filter.includes(index, part))
            };
            let forward = parts().flat_map(|part| {
                index
                    .derived
                    .outgoing(part)
                    .iter()
                    .map(|edge| (edge, false))
            });
            let backward = parts()
                .filter(|_| undirected)
                .flat_map(|part| index.derived.incoming(part).iter().map(|edge| (edge, true)));
            for (edge, reversed) in forward.chain(backward) {
                let kind = edge.kind();
                if !(KINDS.contains(&kind) || (!undirected && FORWARD.contains(&kind)))
                    || !filter.edge(edge)
                {
                    continue;
                }
                let target = index.derived.interface_canonical(edge.node);
                if best.contains_key(&target)
                    || left_out.contains(&target)
                    || !filter.includes(index, edge.node)
                {
                    continue;
                }
                if stepped.insert((node, target)) {
                    let before = ways.get(&node).copied().unwrap_or(1);
                    let own = ways.entry(target).or_default();
                    *own = own.saturating_add(before);
                }
                let exact = edge.is_exact() && !reversed;
                let candidate = (inferred_so_far + u32::from(!exact), node, reversed, exact);
                match found.get(&target) {
                    Some(current) if current.0 <= candidate.0 => {}
                    Some(_) => {
                        found.insert(target, candidate);
                    }
                    None => {
                        found.insert(target, candidate);
                        next.push(target);
                    }
                }
            }
        }
        for node in &next {
            best.insert(*node, found[node]);
        }
        layer = next;
    }
    let reached = goals
        .iter()
        .filter_map(|goal| Some((best.get(goal)?.0, *goal)));
    let asked_to = to;
    let (_, to) = reached.min()?;
    let mut hops = Vec::new();
    let mut current = to;
    while !starts.contains(&current) {
        let (_, before, reversed, exact) = best[&current];
        hops.push(Hop {
            node: current,
            reversed,
            exact,
            ways: ways.get(&current).copied().unwrap_or(1),
        });
        current = before;
    }
    hops.push(Hop {
        node: current,
        reversed: false,
        exact: true,
        ways: 1,
    });
    hops.reverse();
    if let Some(first) = hops.first_mut() {
        first.node = requested(from, first.node);
    }
    if let Some(last) = hops.last_mut() {
        last.node = requested(asked_to, last.node);
    }
    Some(hops)
}

/// Edge kinds that connect ranked hits: what runs what, what extends what.
const CHAIN_KINDS: [EdgeKind; 9] = [
    EdgeKind::Calls,
    EdgeKind::Tests,
    EdgeKind::Inherits,
    EdgeKind::Implements,
    EdgeKind::Mentions,
    EdgeKind::References,
    EdgeKind::Runs,
    EdgeKind::Queries,
    EdgeKind::Writes,
];
const CHAIN_DEPTH: usize = 3;
/// Nodes one search may visit: a query stays within its latency target on any hub.
const CHAIN_VISITS: usize = 512;

/// One link of a chain: the node reached and the line of the relation in the node before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub node: u32,
    pub site: u32,
    pub exact: bool,
}

/// Directed chains of at most [`CHAIN_DEPTH`] edges between `hits`, the ones joining most hits
/// first, at most `limit`. Every link is an emitted edge; nothing connects by name or rank.
pub fn chains(index: &Index, filter: &Filter, hits: &[u32], limit: usize) -> Vec<(u32, Vec<Link>)> {
    let mut found: Vec<(u32, Vec<Link>)> = Vec::new();
    let inferred = |links: &[Link]| links.iter().filter(|link| !link.exact).count();
    for &start in hits {
        let mut visited = 1;
        let mut seen = vec![start];
        let mut layer: Vec<(u32, Vec<Link>)> = vec![(start, Vec::new())];
        for _ in 0..CHAIN_DEPTH {
            let mut next: Vec<(u32, Vec<Link>)> = Vec::new();
            for (node, links) in &layer {
                for edge in index.derived.outgoing(*node) {
                    if !CHAIN_KINDS.contains(&edge.kind())
                        || !filter.edge(edge)
                        || !filter.includes(index, edge.node)
                    {
                        continue;
                    }
                    let extended = || {
                        let mut extended = links.clone();
                        extended.push(Link {
                            node: edge.node,
                            site: edge.line,
                            exact: edge.is_exact(),
                        });
                        extended
                    };
                    if seen.contains(&edge.node) {
                        // As short, but with fewer guesses.
                        let guesses = inferred(links) + usize::from(!edge.is_exact());
                        let known = next.iter_mut().find(|(known, _)| *known == edge.node);
                        if let Some((_, known)) = known
                            && guesses < inferred(known)
                        {
                            *known = extended();
                        }
                        continue;
                    }
                    if visited >= CHAIN_VISITS {
                        continue;
                    }
                    visited += 1;
                    seen.push(edge.node);
                    next.push((edge.node, extended()));
                }
            }
            found.extend(
                next.iter()
                    .filter(|(node, _)| hits.contains(node))
                    .map(|(_, links)| (start, links.clone())),
            );
            layer = next;
        }
    }
    let joined = |chain: &(u32, Vec<Link>)| {
        1 + chain
            .1
            .iter()
            .filter(|link| hits.contains(&link.node))
            .count()
    };
    let rank = |node: u32| {
        hits.iter()
            .position(|&hit| hit == node)
            .unwrap_or(hits.len())
    };
    found.sort_by_key(|chain| {
        (
            std::cmp::Reverse(joined(chain)),
            chain.1.len(),
            chain.1.iter().filter(|link| !link.exact).count(),
            rank(chain.0),
            // The better hit first, declaration order only among equals.
            chain
                .1
                .iter()
                .map(|link| (rank(link.node), link.node))
                .collect::<Vec<_>>(),
        )
    });
    let mut chosen: Vec<(u32, Vec<Link>)> = Vec::new();
    for chain in found {
        // A chain whose hits another chain already joins adds nothing.
        let members = |chain: &(u32, Vec<Link>)| -> Vec<u32> {
            std::iter::once(chain.0)
                .chain(chain.1.iter().map(|link| link.node))
                .filter(|node| hits.contains(node))
                .collect()
        };
        let own = members(&chain);
        if chosen.iter().any(|other| {
            let shown = members(other);
            own.iter().all(|node| shown.contains(node))
        }) {
            continue;
        }
        chosen.push(chain);
        if chosen.len() == limit {
            break;
        }
    }
    chosen
}

/// Writes `~ A path:line >site B path:line ...`: `>site` is the relation's line in the node before.
pub fn write_chain(index: &Index, writer: &mut Writer, start: u32, links: &[Link]) {
    // A file node is its path; a symbol shows its name before the location.
    let name = |node: u32| {
        let label = index.short_label(node);
        if label == index.path_of(node) {
            String::new()
        } else {
            format!("{label} ")
        }
    };
    let mut last_path = index.path_of(start).to_owned();
    let mut text = format!("~ {}{last_path}:{}", name(start), index.line_of(start));
    let mut hops = vec![format!(
        "{last_path}:{} {}",
        index.line_of(start),
        name(start)
    )];
    for link in links {
        let path = index.path_of(link.node);
        let mark = if link.exact { "" } else { "?" };
        let location = if path == last_path {
            format!(":{}", index.line_of(link.node))
        } else {
            format!("{path}:{}", index.line_of(link.node))
        };
        text.push_str(&format!(
            " >{}{mark} {}{location}",
            link.site,
            name(link.node)
        ));
        hops.push(format!(
            "{path}:{} {}site {} {}",
            index.line_of(link.node),
            name(link.node),
            link.site,
            if link.exact { "exact" } else { "inferred" },
        ));
        path.clone_into(&mut last_path);
    }
    writer.line(
        &text,
        &[("t", Value::Str("chain")), ("hops", Value::Strings(&hops))],
    );
}

/// The relation that a step takes and the declaration of the using side that holds it. The
/// strongest one counts, then a call, then the first in the file.
fn step<'a>(
    index: &'a Index,
    filter: &Filter,
    from: u32,
    to: u32,
    exact: bool,
) -> Option<(u32, &'a EdgeRecord)> {
    let to = index.derived.interface_canonical(to);
    let parts = index
        .derived
        .interface_parts(index.derived.interface_canonical(from));
    let edges = parts
        .filter(|&part| filter.includes(index, part))
        .flat_map(|part| {
            index
                .derived
                .outgoing(part)
                .iter()
                .map(move |edge| (part, edge))
        });
    let known = edges.filter(|(_, edge)| {
        (KINDS.contains(&edge.kind()) || FORWARD.contains(&edge.kind()))
            && index.derived.interface_canonical(edge.node) == to
            && filter.edge(edge)
            && (!exact || edge.is_exact())
    });
    known.min_by_key(|&(part, edge)| {
        let calls = matches!(edge.kind(), EdgeKind::Calls | EdgeKind::Tests);
        (!edge.is_exact(), !calls, part != from, edge.line)
    })
}

pub fn render(
    index: &Index,
    filter: &Filter,
    root: &Path,
    ends: &Ends,
    json: bool,
    budget: usize,
) -> Option<String> {
    // An undirected path is inferred by construction, so `--exact` never falls back to it, and
    // a question for a way around a node means the direction of the code.
    let (from, to, without) = (&ends.from[..], &ends.to[..], &ends.without[..]);
    let both_ways = !filter.exact && without.is_empty();
    let hops = shortest(index, filter, from, to, without, false)
        .or_else(|| both_ways.then(|| shortest(index, filter, from, to, without, true))?)?;
    let mut writer = Writer::new(json, budget);
    writer.read_sources(root);
    for (position, hop) in hops.iter().enumerate() {
        let marker = if position == 0 {
            "."
        } else if hop.reversed {
            "<"
        } else {
            ">"
        };
        let mark = if hop.exact { "" } else { "?" };
        let label = index.label(hop.node);
        let path = index.path_of(hop.node);
        let line = index.line_of(hop.node);
        // `>47 if ready`: where and when the node before (behind, for `<`) uses the other one.
        let before = position.checked_sub(1).map(|before| hops[before].node);
        let pair = before.map(|before| match hop.reversed {
            true => (hop.node, before),
            false => (before, hop.node),
        });
        let mut record = vec![
            ("t", Value::Str("edge")),
            ("rel", Value::Str(if hop.reversed { "in" } else { "out" })),
            ("name", Value::Str(&label)),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(line))),
            (
                "conf",
                Value::Str(if hop.exact { "exact" } else { "inferred" }),
            ),
        ];
        let mut site = String::new();
        let repeats;
        let when;
        if let Some((user, used)) = pair
            && let Some((part, edge)) = step(index, filter, user, used, hop.exact)
        {
            site.push_str(" >");
            // A split class can hold the use in another file than the one shown.
            if index.path_of(part) != index.path_of(user) {
                let file = index.path_of(part);
                site.push_str(file);
                site.push(':');
                record.push(("site_path", Value::Str(file)));
            }
            site.push_str(&edge.line.to_string());
            record.push(("site", Value::Int(u64::from(edge.line))));
            record.push(("kind", Value::Str(edge.kind().id())));
            if matches!(edge.kind(), EdgeKind::Calls | EdgeKind::Tests) {
                // Outgoing records point at the actual declaration, which may be
                // another part of the interface named by the path.
                let pair = (part, edge.node);
                let more;
                (repeats, more) = show::repeated_lines(index, pair, edge);
                show::write_repeats(&mut site, &mut record, &repeats, more);
                when = if more == 0 {
                    show::condition(index, &mut writer, part, edge.node, edge.line, &repeats)
                } else {
                    show::condition_of_all(index, &mut writer, pair, edge)
                };
                if let Some(guard) = &when {
                    site.push(' ');
                    site.push_str(guard);
                    record.push(("when", Value::Str(guard)));
                }
            } else {
                site.push(' ');
                site.push_str(edge.kind().id());
            }
        }
        if label == path {
            writer.line(&format!("{marker} {path}{mark}{site}"), &record);
        } else {
            writer.location_line(
                &format!("{marker} {}", index.short_label(hop.node)),
                path,
                line,
                &format!("{mark}{site}"),
                &record,
            );
        }
    }
    let ways = hops.last().map_or(1, |hop| hop.ways);
    if ways > 1 {
        writer.line(
            &format!("! 1 of {ways} paths of this length"),
            &[
                ("t", Value::Str("note")),
                ("paths", Value::Int(u64::from(ways))),
            ],
        );
    }
    Some(writer.finish())
}
