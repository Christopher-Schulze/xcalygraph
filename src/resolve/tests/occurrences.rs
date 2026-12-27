//! The index gives back every use that was resolved: grouping a relation loses no occurrence.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use super::{RESOLVED, graph_of};
use crate::domain::graph::{Confidence, Edge, Graph};
use crate::infra::store::container::{self, Container, Kind};
use crate::infra::store::derived::{Derived, build_image};

/// Kind, confidence, line, byte and owner of an occurrence behind its two ends.
type Site = (String, String, &'static str, bool, u32, u32, u32);

fn site(edge: &Edge, name: impl Fn(u32) -> String) -> Site {
    (
        name(edge.source),
        name(edge.target),
        edge.kind.id(),
        edge.confidence == Confidence::Exact,
        edge.line,
        edge.byte,
        edge.owner,
    )
}

/// A node by its file and its place in it, which every numbering keeps.
fn resolved_name(graph: &Graph, node: u32) -> String {
    let count = graph.symbols.len() as u32;
    let Some(file) = node.checked_sub(count) else {
        let file = &graph.files[graph.symbols[node as usize].file as usize];
        return format!("{}#{}", file.path, node - file.first_symbol);
    };
    graph.files[file as usize].path.clone()
}

fn stored_name(index: &Derived, node: u32) -> String {
    let count = index.symbols_iter().count() as u32;
    let files = index.files();
    let Some(file) = node.checked_sub(count) else {
        let after = files.partition_point(|file| file.first_symbol <= node);
        let owner = files[..after]
            .iter()
            .rev()
            .find(|file| node < file.first_symbol + file.symbol_count);
        return owner.map_or_else(String::new, |file| {
            format!("{}#{}", index.string(file.path), node - file.first_symbol)
        });
    };
    index.string(files[file as usize].path).to_owned()
}

/// The resolved sites of `root` and those the index gives from the sources and from the targets.
fn census(root: &Path, scratch: &Path) -> Result<[BTreeSet<Site>; 3], Box<dyn Error>> {
    RESOLVED.set(Some(Vec::new()));
    let graph = graph_of(root)?;
    let edges = RESOLVED.take().unwrap_or_default();
    let resolved = edges
        .iter()
        .map(|edge| site(edge, |node| resolved_name(&graph, node)))
        .collect();
    let nodes = (graph.symbols.len() + graph.files.len()) as u32;
    let bytes = build_image(graph, &[], &[], &[], None, |sections| {
        container::build(Kind::Image, sections)
    });
    fs::write(scratch, bytes)?;
    let index = Container::open(scratch, Kind::Image).map_err(|error| error.to_string())?;
    let index = Derived::open(index).ok_or("no image")?;
    let mut outgoing = BTreeSet::new();
    let mut incoming = BTreeSet::new();
    for node in 0..nodes {
        for record in index.outgoing(node) {
            index.visit_occurrences(node, record.node, record, |edge| {
                outgoing.insert(site(&edge, |node| stored_name(&index, node)));
            });
        }
        for record in index.incoming(node) {
            index.visit_occurrences(record.node, node, record, |edge| {
                incoming.insert(site(&edge, |node| stored_name(&index, node)));
            });
        }
    }
    Ok([resolved, outgoing, incoming])
}

/// Every root under `tests/fixtures/resolve/`, or those listed in `SILPHSCOPE_SITE_ROOTS`.
#[test]
fn the_index_gives_back_every_resolved_site() -> Result<(), Box<dyn Error>> {
    let dir = crate::infra::testdir::TestDir::new("site-census")?;
    // Uses on one line behind multibyte text, far into the file and of mixed certainty.
    dir.write(
        "many/a.py",
        &format!(
            "def step():\n    return 1\n\ndef total():\n    'ä'; step(); step()\n    step()\n    return step\n\n{}\n\nstep(); step()\n",
            "#".repeat(70_000)
        ),
    )?;
    let mut roots: Vec<PathBuf> = match std::env::var_os("SILPHSCOPE_SITE_ROOTS") {
        Some(roots) => std::env::split_paths(&roots).collect(),
        None => {
            let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resolve");
            let entries = fs::read_dir(fixtures)?.map(|entry| entry.map(|entry| entry.path()));
            let mut roots = entries.collect::<Result<Vec<_>, _>>()?;
            roots.retain(|root| root.is_dir());
            roots.sort();
            roots
        }
    };
    roots.push(dir.path().join("many"));
    let mut most = 0;
    for root in &roots {
        let [resolved, outgoing, incoming] = census(root, &dir.path().join("image"))?;
        let grouped: BTreeSet<_> = resolved.iter().map(|it| (&it.0, &it.1, it.2)).collect();
        most = resolved.len() - grouped.len();
        eprintln!(
            "{}\t{} sites\t{} relations",
            root.display(),
            resolved.len(),
            grouped.len()
        );
        for (side, stored) in [("source", &outgoing), ("target", &incoming)] {
            let lost: Vec<_> = resolved.difference(stored).take(3).collect();
            let invented: Vec<_> = stored.difference(&resolved).take(3).collect();
            assert!(
                lost.is_empty() && invented.is_empty(),
                "{} from the {side}: lost {lost:?}, invented {invented:?}",
                root.display()
            );
        }
    }
    assert_eq!(most, 3, "three calls in `total`, two behind it");
    Ok(())
}
