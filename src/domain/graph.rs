//! Resolved knowledge graph: files, symbols, edges and derived data (`docs/documentation.md`, Resolution).

use super::facts::{EnvAccess, FieldName, SymKind};
use super::filetype::FileType;
use super::role::Role;
use crate::domain::name::Name;

/// Node ids: symbols are `0..symbols.len()`, files follow.
pub type NodeId = u32;
pub const NONE: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum SiteKind {
    Definition = 1,
    Document = 2,
    /// A script reads the key through an import of its file.
    Read = 3,
    /// Code names the key in a string, whatever loads the file.
    NamedRead = 4,
}

impl SiteKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Definition),
            2 => Some(Self::Document),
            3 => Some(Self::Read),
            4 => Some(Self::NamedRead),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum EdgeKind {
    Calls = 1,
    Uses,
    Inherits,
    Implements,
    Imports,
    Mentions,
    Tests,
    References,
    Runs,
    Queries,
    Embeds,
    Writes,
}

pub const EDGE_KINDS: [EdgeKind; 12] = [
    EdgeKind::Calls,
    EdgeKind::Uses,
    EdgeKind::Inherits,
    EdgeKind::Implements,
    EdgeKind::Imports,
    EdgeKind::Mentions,
    EdgeKind::Tests,
    EdgeKind::References,
    EdgeKind::Runs,
    EdgeKind::Queries,
    EdgeKind::Embeds,
    EdgeKind::Writes,
];

impl EdgeKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        EDGE_KINDS.into_iter().find(|kind| *kind as u8 == value)
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Calls => "calls",
            Self::Uses => "uses",
            Self::Inherits => "inherits",
            Self::Implements => "implements",
            Self::Imports => "imports",
            Self::Mentions => "mentions",
            Self::Tests => "tests",
            Self::References => "references",
            Self::Runs => "runs",
            Self::Queries => "queries",
            Self::Embeds => "embeds",
            Self::Writes => "writes",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Confidence {
    Exact = 1,
    Inferred = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Edge {
    pub source: NodeId,
    pub target: NodeId,
    pub kind: EdgeKind,
    pub confidence: Confidence,
    /// Line of the reference in the source's file.
    pub line: u32,
    /// Zero-based file byte, or NO_BYTE when the producer only knows a line.
    pub byte: u32,
    /// A file-level load can belong to a nested symbol (one-based file-local ordinal).
    pub owner: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphFile {
    pub path: String,
    /// Size in KiB, rounded up.
    pub kib: u32,
    pub role: Role,
    pub file_type: Option<FileType>,
    pub module: u32,
    pub lines: u32,
    /// Symbols of this file: `symbols[first..first + count]`.
    pub first_symbol: u32,
    pub symbol_count: u32,
    /// Unresolved references counted as ambiguous (resolution step 8).
    pub ambiguous: u32,
    pub entry: bool,
    pub coverage: crate::domain::facts::Coverage,
    /// Leading file comment (module documentation).
    pub doc: String,
    /// Config key paths and env definition names, for the search index only.
    pub keys: String,
    /// Words of top-level code outside symbols, for the search index only.
    pub terms: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphSymbol {
    pub file: u32,
    pub kind: SymKind,
    pub name: Name,
    /// Qualified name: module path, enclosing types, name.
    pub qualified: Name,
    pub parent: u32,
    pub line: u32,
    pub end_line: u32,
    pub signature: Name,
    pub doc: String,
    /// Body words for search ([`crate::domain::facts::Symbol::terms`]).
    pub terms: String,
    pub exported: bool,
    pub flags: u8,
    pub rank: f32,
}

/// Whether a symbol name is a selector or named block of a stylesheet: `.card`, `#top`, `@spin`.
/// Markup uses the same few everywhere, so they say nothing about the code around them: they stay
/// out of the rank, of the search words of users and of the card of a component.
pub fn is_selector(name: &str) -> bool {
    name.starts_with(['.', '#', '@'])
}

/// Whether a qualified name (`::` normalized to `.`) ends with the dotted `suffix` at a name
/// boundary: `internal/store.Store.Get` ends with `Store.Get` and `store.Store.Get`.
pub fn has_qualified_suffix(qualified: &str, suffix: &str) -> bool {
    qualified
        .strip_suffix(suffix)
        .is_some_and(|head| head.is_empty() || head.ends_with(['.', '/']))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    /// Display name: package directory, crate module path or file.
    pub name: String,
    pub files: u32,
    pub symbols: u32,
    /// Longest-path level on the condensed module DAG.
    pub layer: u32,
    /// Strongly connected component id; modules sharing one form a cycle.
    pub cycle: u32,
}

/// Aggregated module dependency (module graph).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModuleEdge {
    pub source: u32,
    pub target: u32,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct External {
    pub module: u32,
    pub name: String,
    pub uses: u32,
}

/// Environment variable read or definition site.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EnvSite {
    pub name: String,
    pub node: NodeId,
    pub line: u32,
    /// 0 for reads; the `EnvSource` discriminant for definitions; `ENV_WRITE_FLAG` for writes.
    pub source: u32,
}

/// Flag in `EnvSite.source` and `EnvRecord.source`; definition sources occupy the low byte.
pub const ENV_WRITE_FLAG: u32 = 1 << 31;
pub const ENV_SETUP_WRITE: u32 = ENV_WRITE_FLAG | 1;

/// Definitions never carry the write flag.
pub fn is_env_definition(source: u32) -> bool {
    source != 0 && !is_env_write(source)
}
/// A source-proven environment assignment.
pub fn is_env_write(source: u32) -> bool {
    source & ENV_WRITE_FLAG != 0
}
/// Reads retain their original zero encoding.
pub fn is_env_read(source: u32) -> bool {
    source == 0
}
/// A valid definition discriminant, never a write.
pub fn env_definition_source(source: u32) -> Option<super::facts::EnvSource> {
    is_env_definition(source)
        .then(|| u8::try_from(source).ok())
        .flatten()
        .and_then(super::facts::EnvSource::from_u8)
}
/// The extraction access to its persisted source namespace.
pub fn env_access_source(access: EnvAccess) -> u32 {
    match access {
        EnvAccess::Read => 0,
        EnvAccess::Write => ENV_WRITE_FLAG,
        EnvAccess::SetupWrite => ENV_SETUP_WRITE,
    }
}

/// Symbol field names for cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldList {
    pub symbol: u32,
    pub names: Vec<FieldName>,
}

/// Set on resolved symbols participating in a source-proven TypeScript global interface group.
pub const FLAG_TYPESCRIPT_GLOBAL_INTERFACE: u8 = 32;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Graph {
    pub files: Vec<GraphFile>,
    /// A configuration key or named document reference: owner node, source line, name, kind.
    /// These sites are not symbols. A matching document reference is inferred evidence.
    pub sites: Vec<(NodeId, u32, Name, SiteKind)>,
    pub symbols: Vec<GraphSymbol>,
    /// Stable symbol IDs parallel to `symbols` (see [`stable_ids`]); filled by the
    /// resolver assembly, empty on graphs built without it.
    pub stable_ids: Vec<u64>,
    pub edges: Vec<Edge>,
    /// Full groups with distinct witnesses. Never traversed as graph adjacency.
    pub occurrences: Vec<Edge>,
    pub modules: Vec<Module>,
    pub module_edges: Vec<ModuleEdge>,
    pub externals: Vec<External>,
    pub envs: Vec<EnvSite>,
    pub fields: Vec<FieldList>,
    /// (physical interface symbol, canonical symbol) pairs, sorted by physical symbol.
    pub interface_groups: Vec<(u32, u32)>,
    /// (type, member) pairs: methods and associated items of each type, sorted.
    pub members: Vec<(u32, u32)>,
    /// Doc references to missing files or members: (referring node, line, reference text).
    pub stale: Vec<(NodeId, u32, Name)>,
    /// Names of references that stayed ambiguous or unresolved although symbols carry them,
    /// sorted: such symbols are never reported dead.
    pub ambiguous_names: Vec<Name>,
    /// Per-file ambiguous names before the global sort and dedup (file index, name);
    /// persisted so an incremental refresh can rebuild clean files' outcomes exactly.
    pub ambiguous_by_file: Vec<(u32, Name)>,
}

/// Bits of the path hash in a stable symbol ID.
pub const STABLE_PATH_BITS: u32 = 40;
/// Bits of the symbol hash in a stable symbol ID.
pub const STABLE_SYMBOL_BITS: u32 = 24;

/// Stable symbol IDs parallel to `symbols`: the top 40 bits hash the file path, the
/// low 24 bits hash (qualified name, kind, occurrence among equals in the file).
/// Assignment depends only on the symbol set, so a fresh build and an incremental
/// update with the same content produce the same IDs in any symbol order (TASK 228).
/// Collisions within one path-hash group resolve by deterministic probing in
/// canonical (qualified name, kind, occurrence, signature) order. Line-immune
/// incoming edges are an encoding property: the graph stores forward edges only,
/// and segment storage derives incoming records without lines.
pub fn stable_ids(files: &[GraphFile], symbols: &[GraphSymbol]) -> Vec<u64> {
    use xxhash_rust::xxh3::xxh3_64;
    let path_mask: u64 = (1u64 << STABLE_PATH_BITS) - 1;
    let symbol_mask: u64 = (1u64 << STABLE_SYMBOL_BITS) - 1;
    let path_hashes: Vec<u64> = files
        .iter()
        .map(|file| xxh3_64(file.path.as_bytes()) & path_mask)
        .collect();
    let mut order: Vec<usize> = (0..symbols.len()).collect();
    order.sort_by(|&a, &b| {
        let (x, y) = (&symbols[a], &symbols[b]);
        let (qx, qy): (&str, &str) = (&x.qualified, &y.qualified);
        let (sx, sy): (&str, &str) = (&x.signature, &y.signature);
        x.file
            .cmp(&y.file)
            .then_with(|| qx.cmp(qy))
            .then_with(|| x.kind.cmp(&y.kind))
            .then_with(|| sx.cmp(sy))
            .then_with(|| x.line.cmp(&y.line))
            .then_with(|| a.cmp(&b))
    });
    let mut ids = vec![0u64; symbols.len()];
    let mut group: Option<(u32, &str, SymKind)> = None;
    let mut occurrence: u32 = 0;
    let mut used_by_path: std::collections::HashMap<u64, std::collections::HashSet<u64>> =
        std::collections::HashMap::new();
    for &index in &order {
        let symbol = &symbols[index];
        let key = (symbol.file, &*symbol.qualified, symbol.kind);
        if group == Some(key) {
            occurrence += 1;
        } else {
            group = Some(key);
            occurrence = 0;
        }
        let mut input = Vec::with_capacity(symbol.qualified.len() + 6);
        input.extend_from_slice(symbol.qualified.as_bytes());
        input.push(0xFF);
        input.push(symbol.kind as u8);
        input.extend_from_slice(&occurrence.to_le_bytes());
        let hash24 = xxh3_64(&input) & symbol_mask;
        let path_hash = path_hashes[symbol.file as usize];
        // 0xFFFFFF is the reserved file-node suffix in this namespace, and ID 0
        // must never be assigned (it marks "no parent" in segment records).
        let used = used_by_path.entry(path_hash).or_insert_with(|| {
            let mut reserved = std::collections::HashSet::new();
            reserved.insert(symbol_mask);
            if path_hash == 0 {
                reserved.insert(0);
            }
            reserved
        });
        let value = probe_value(hash24, used, symbol_mask);
        ids[index] = (path_hash << STABLE_SYMBOL_BITS) | value;
    }
    ids
}

/// Number of stable-ID segments (TASK 228 layout decision from the 2026-12-15
/// experiment: S=128 by path hash balanced best against write-set size).
pub const STABLE_SEGMENTS: usize = 128;

/// Segment of a stable ID: the top 7 bits of its path hash.
pub fn stable_segment(stable_id: u64) -> usize {
    ((stable_id >> (STABLE_SYMBOL_BITS + STABLE_PATH_BITS - 7)) & 0x7F) as usize
}

/// Segment of a file path. The derived files table is sorted by (segment, path), so query
/// code binary-searches the segment range instead of scanning every file.
pub fn path_segment(path: &str) -> usize {
    stable_segment(
        (xxhash_rust::xxh3::xxh3_64(path.as_bytes()) & ((1u64 << STABLE_PATH_BITS) - 1))
            << STABLE_SYMBOL_BITS,
    )
}

fn probe_value(hash24: u64, used: &mut std::collections::HashSet<u64>, mask: u64) -> u64 {
    let mut value = hash24 & mask;
    while !used.insert(value) {
        value = (value + 1) & mask;
    }
    value
}

impl Graph {
    pub fn node_count(&self) -> usize {
        self.symbols.len() + self.files.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::facts::Coverage;
    use crate::domain::role::Role;

    fn test_file(path: &str) -> GraphFile {
        GraphFile {
            path: path.to_owned(),
            kib: 1,
            role: Role::Src,
            file_type: None,
            module: 0,
            lines: 10,
            first_symbol: 0,
            symbol_count: 0,
            ambiguous: 0,
            entry: false,
            coverage: Coverage::Complete,
            doc: String::new(),
            keys: String::new(),
            terms: String::new(),
        }
    }

    fn test_symbol(
        file: u32,
        qualified: &str,
        kind: SymKind,
        signature: &str,
        line: u32,
    ) -> GraphSymbol {
        GraphSymbol {
            file,
            kind,
            name: Name::new(qualified.rsplit('.').next().unwrap_or(qualified)),
            qualified: Name::new(qualified),
            parent: NONE,
            line,
            end_line: line,
            signature: Name::new(signature),
            doc: String::new(),
            terms: String::new(),
            exported: true,
            flags: 0,
            rank: 0.0,
        }
    }

    #[test]
    fn ids_are_order_independent_and_line_immune() {
        let files = vec![test_file("src/a.rs"), test_file("src/b.rs")];
        let symbols = vec![
            test_symbol(0, "a::alpha", SymKind::Fn, "fn alpha()", 3),
            test_symbol(0, "a::beta", SymKind::Fn, "fn beta(x: u32)", 9),
            test_symbol(1, "b::gamma", SymKind::Struct, "struct Gamma", 1),
        ];
        let ids = stable_ids(&files, &symbols);
        let mut shuffled = symbols.clone();
        shuffled.reverse();
        let shuffled_ids = stable_ids(&files, &shuffled);
        let by_signature = |syms: &[GraphSymbol], ids: &[u64]| {
            syms.iter()
                .zip(ids)
                .map(|(s, id)| (s.signature.to_owned(), *id))
                .collect::<std::collections::HashMap<_, _>>()
        };
        assert_eq!(
            by_signature(&symbols, &ids),
            by_signature(&shuffled, &shuffled_ids)
        );
        let shifted: Vec<GraphSymbol> = symbols
            .iter()
            .map(|s| GraphSymbol {
                line: s.line + 100,
                ..s.clone()
            })
            .collect();
        assert_eq!(ids, stable_ids(&files, &shifted));
    }

    #[test]
    fn equal_names_get_distinct_ids_and_rename_changes_id() {
        let files = vec![test_file("src/a.rs")];
        let symbols = vec![
            test_symbol(
                0,
                "a::insert",
                SymKind::Method,
                "fn insert(&mut self, x: u32)",
                3,
            ),
            test_symbol(
                0,
                "a::insert",
                SymKind::Method,
                "fn insert(&mut self, x: &str)",
                8,
            ),
            test_symbol(
                0,
                "a::insert",
                SymKind::Method,
                "fn insert(&mut self, x: u32)",
                3,
            ),
        ];
        let ids = stable_ids(&files, &symbols);
        let unique: std::collections::HashSet<u64> = ids.iter().copied().collect();
        assert_eq!(unique.len(), 3);
        let renamed = vec![
            test_symbol(
                0,
                "a::insert",
                SymKind::Method,
                "fn insert(&mut self, x: u32)",
                3,
            ),
            test_symbol(
                0,
                "a::push",
                SymKind::Method,
                "fn insert(&mut self, x: &str)",
                8,
            ),
            test_symbol(
                0,
                "a::insert",
                SymKind::Method,
                "fn insert(&mut self, x: u32)",
                3,
            ),
        ];
        let renamed_ids = stable_ids(&files, &renamed);
        assert_ne!(ids[1], renamed_ids[1]);
    }

    #[test]
    fn probing_resolves_forced_collisions() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(probe_value(5, &mut used, 0xFF), 5);
        assert_eq!(probe_value(5, &mut used, 0xFF), 6);
        assert_eq!(probe_value(6, &mut used, 0xFF), 7);
        assert_eq!(probe_value(0xFF, &mut used, 0xFF), 0xFF);
        assert_eq!(probe_value(0xFF, &mut used, 0xFF), 0);
    }
}
