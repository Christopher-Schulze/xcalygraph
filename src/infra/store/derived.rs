//! `derived` file: fixed-size little-endian records read zero-copy from the memory map
//! (`docs/documentation.md`, Architecture, index files). Strings are ids into one interned string table.

use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;

mod posting_code;
pub mod search_reuse;

use super::codec::{Decoder, Encoder};
use super::container::{Container, Kind};
use crate::domain::corpus::{DirFingerprint, RuleInput};
use crate::domain::facts::{Coverage, FLAG_TYPESCRIPT_AUGMENTATION, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::{
    Confidence, Edge, EdgeKind, FLAG_TYPESCRIPT_GLOBAL_INTERFACE, Graph, GraphFile, GraphSymbol,
    STABLE_SEGMENTS, SiteKind, path_segment,
};
use crate::domain::hash::FastMap;
use crate::domain::name::Name;
use crate::domain::role::Role;
use crate::domain::search::{self, FIELDS};

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct SymbolRecord {
    pub name: u32,
    /// Qualified name without the trailing name (`pkg/store.Store.`), shared by all symbols of a
    /// module and parent chain; the whole qualified name when `whole` is set.
    pub prefix: u32,
    pub signature: u32,
    pub doc: u32,
    pub file: u32,
    pub parent: u32,
    pub line: u32,
    pub end_line: u32,
    pub rank: f32,
    pub kind: u8,
    pub flags: u8,
    pub exported: u8,
    pub whole: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct FileRecord {
    pub path: u32,
    pub module: u32,
    pub lines: u32,
    /// Size in KiB, rounded up.
    pub kib: u32,
    pub first_symbol: u32,
    pub symbol_count: u32,
    pub ambiguous: u32,
    pub doc: u32,
    pub role: u8,
    pub file_type: u8,
    pub entry: u8,
    pub coverage: u8,
}

/// One adjacency entry: `node` is the target in the forward list, the source in the reverse.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct EdgeRecord {
    pub node: u32,
    pub line: u32,
    pub kind: u8,
    pub confidence: u8,
    pub position: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ModuleRecord {
    pub name: u32,
    pub files: u32,
    pub symbols: u32,
    pub layer: u32,
    pub cycle: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ModuleEdgeRecord {
    pub source: u32,
    pub target: u32,
    pub count: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ExternalRecord {
    pub module: u32,
    pub name: u32,
    pub uses: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct EnvRecord {
    pub name: u32,
    pub node: u32,
    pub line: u32,
    pub source: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct SiteRecord {
    pub name: u32,
    pub node: u32,
    pub line: u32,
    pub kind: u8,
    pub pad: [u8; 3],
}

impl SiteRecord {
    pub fn kind(&self) -> Option<SiteKind> {
        SiteKind::from_u8(self.kind)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct FieldsRecord {
    pub symbol: u32,
    /// Comma-separated field tokens.
    pub names: u32,
}

/// Token of the search index: byte offset of its postings and their count; sorted by token text.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct TokenRecord {
    pub token: u32,
    pub start: u32,
    pub count: u32,
}

/// One directory's bulk-listing fingerprint (TASK 232 quiet check).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct DirFpRecord {
    /// Root-relative directory path string id (`""` for the root itself).
    pub path: u32,
    /// 1 when `fp_lo`/`fp_hi` hold a usable fingerprint, else 0.
    pub valid: u8,
    pub pad: [u8; 3],
    pub fp_lo: u64,
    pub fp_hi: u64,
}

/// One consulted rule file (TASK 232 quiet check). `flags`: bit 0 present,
/// bit 1 the global gitignore excludes file, bit 2 a config candidate of
/// the global-excludes resolution, bit 3 stored relative to home.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct RuleInputRecord {
    pub path: u32,
    pub flags: u8,
    pub pad: [u8; 3],
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub device: u64,
    pub inode: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
}

/// Term frequency of one token per field of one node, 4 bits per field (capped at 15);
/// posting lists are sorted by node and stored as in `posting_code`.
#[derive(Debug, Clone, Copy)]
pub struct PostingRecord {
    pub node: u32,
    pub packed: u32,
}

impl PostingRecord {
    pub fn tf(&self, field: usize) -> u8 {
        ((self.packed >> (field * 4)) & 0xf) as u8
    }

    fn add(&mut self, field: usize) {
        if self.tf(field) < 15 {
            self.packed += 1 << (field * 4);
        }
    }
}

/// Token count per field of one node (BM25F length normalization), capped at 255.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct LengthRecord {
    pub lengths: [u8; FIELDS],
}

mod section {
    pub const STRINGS: usize = 0;
    pub const STRING_OFFSETS: usize = 1;
    pub const FILES: usize = 2;
    pub const SYMBOLS: usize = 3;
    pub const FORWARD_OFFSETS: usize = 4;
    pub const FORWARD: usize = 5;
    pub const REVERSE_OFFSETS: usize = 6;
    pub const REVERSE: usize = 7;
    pub const MODULES: usize = 8;
    pub const MODULE_EDGES: usize = 9;
    pub const EXTERNALS: usize = 10;
    pub const ENVS: usize = 11;
    pub const FIELDS: usize = 12;
    pub const TOKENS: usize = 13;
    pub const POSTINGS: usize = 14;
    pub const LENGTHS: usize = 15;
    pub const AVERAGES: usize = 16;
    pub const MEMBERS: usize = 17;
    pub const STALE: usize = 18;
    pub const AMBIGUOUS: usize = 19;
    pub const INTERFACE_GROUPS: usize = 20;
    pub const SITES: usize = 21;
    /// Per-file surface hashes in permuted file order (TASK 217).
    pub const SURFACE_HASHES: usize = 22;
    /// (permuted file, name string id) pairs, before the global sort and dedup.
    pub const AMBIGUOUS_BY_FILE: usize = 23;
    /// Per-directory bulk-listing fingerprints, sorted by path (TASK 232).
    pub const DIR_FINGERPRINTS: usize = 24;
    /// Consulted rule files, sorted by path (TASK 232).
    pub const RULE_INPUTS: usize = 25;
    pub const OCCURRENCE_GROUPS: usize = 26;
    pub const OCCURRENCES: usize = 27;
    /// (permuted file, exported name, local name) string ids.
    pub const EXPORT_ALIASES: usize = 28;
    pub const COUNT: usize = 29;
    /// Per-segment sections of the image format, after the global slots. The global
    /// SYMBOLS/FORWARD/REVERSE slots stay empty in an image.
    pub const SEG_KINDS: usize = 7;
    pub const SEG_SYMBOLS: usize = 0;
    pub const SEG_OUT_SYMBOLS: usize = 1;
    pub const SEG_OUT_SYMBOL_OFFSETS: usize = 2;
    pub const SEG_OUT_FILES: usize = 3;
    pub const SEG_OUT_FILE_OFFSETS: usize = 4;
    pub const SEG_INCOMING: usize = 5;
    pub const SEG_INCOMING_OFFSETS: usize = 6;
    /// Total section count of an image container.
    pub const IMAGE_COUNT: usize = COUNT + super::STABLE_SEGMENTS * SEG_KINDS;

    pub fn segment_section(segment: usize, kind: usize) -> usize {
        COUNT + segment * SEG_KINDS + kind
    }
}

#[derive(Default)]
struct Interner {
    blob: Vec<u8>,
    offsets: Vec<u32>,
    ids: FastMap<Name, u32>,
}

impl Interner {
    /// `capacity`: expected number of interned texts.
    fn new(capacity: usize) -> Self {
        let mut interner = Self {
            offsets: vec![0],
            ids: FastMap::with_capacity_and_hasher(capacity, Default::default()),
            ..Self::default()
        };
        interner.id("");
        interner
    }

    /// Appends without deduplication: for texts that are almost always unique (signatures,
    /// docs), hashing costs more than the duplicates.
    fn append(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let id = (self.offsets.len() - 1) as u32;
        self.blob.extend_from_slice(text.as_bytes());
        self.offsets.push(self.blob.len() as u32);
        id
    }

    fn id(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.ids.get(text) {
            return id;
        }
        let id = (self.offsets.len() - 1) as u32;
        self.blob.extend_from_slice(text.as_bytes());
        self.offsets.push(self.blob.len() as u32);
        self.ids.insert(Name::new(text), id);
        id
    }
}

/// The record vectors of one serialized graph, before section slicing.
struct Built {
    strings_blob: Vec<u8>,
    strings_offsets: Vec<u32>,
    files: Vec<FileRecord>,
    symbols: Vec<SymbolRecord>,
    forward_offsets: Vec<u32>,
    forward: Vec<EdgeRecord>,
    reverse_offsets: Vec<u32>,
    reverse: Vec<EdgeRecord>,
    modules: Vec<ModuleRecord>,
    module_edges: Vec<ModuleEdgeRecord>,
    externals: Vec<ExternalRecord>,
    envs: Vec<EnvRecord>,
    fields: Vec<FieldsRecord>,
    export_aliases: Vec<[u32; 3]>,
    tokens: Vec<TokenRecord>,
    sites: Vec<SiteRecord>,
    occurrence_groups: Vec<OccurrenceGroup>,
    occurrences: Vec<u8>,
    postings: Vec<u8>,
    lengths: Vec<LengthRecord>,
    averages: [f32; FIELDS],
    members: Vec<[u32; 2]>,
    stale: Vec<[u32; 3]>,
    ambiguous: Vec<u32>,
    ambiguous_by_file: Vec<[u32; 2]>,
    interface_groups: Vec<[u32; 2]>,
    dir_fingerprints: Vec<DirFpRecord>,
    rule_inputs: Vec<RuleInputRecord>,
}

/// Serializes the graph and its search index into record vectors. The fingerprint
/// side data (TASK 232) is interned first, in sorted path order, so string ids
/// are deterministic; graph strings follow it.
fn build_records(
    mut graph: Graph,
    dirs: &[DirFingerprint],
    inputs: &[RuleInput],
    reuse: Option<(&Derived, &[u32])>,
) -> Built {
    let graph = &mut graph;
    let nodes = graph.node_count();
    let (positions, occurrence_groups, occurrences) = encode_occurrences(graph);
    graph.occurrences = Vec::new();
    let (forward_offsets, forward) = adjacency(nodes, graph, &positions, false);
    let (reverse_offsets, reverse) = adjacency(nodes, graph, &positions, true);
    drop(positions);
    crate::infra::alloc_stats::stage("derive-adjacency");
    // The search index only needs the names of callers; edges are its peak's largest input. It
    // runs before the records exist and is the last reader of the body words.
    let patched = reuse.and_then(|(old, changed)| {
        let edges = (&forward_offsets[..], &forward[..]);
        search_reuse::patched(graph, old, changed, edges)
    });
    let index = match patched {
        Some(index) => index,
        None => {
            let used_by = used_by_names(graph, |_| true);
            graph.edges = Vec::new();
            search_index(graph, &used_by)
        }
    };
    graph.edges = Vec::new();
    crate::infra::alloc_stats::stage("derive-search");
    let mut strings =
        Interner::new(graph.files.len() + graph.symbols.len() * 2 + dirs.len() + inputs.len());
    let mut sorted_dirs: Vec<&DirFingerprint> = dirs.iter().collect();
    sorted_dirs.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    let dir_fingerprints: Vec<DirFpRecord> = sorted_dirs
        .iter()
        .map(|dir| DirFpRecord {
            path: strings.id(&dir.path),
            valid: u8::from(dir.valid),
            pad: [0; 3],
            fp_lo: dir.fingerprint as u64,
            fp_hi: (dir.fingerprint >> 64) as u64,
        })
        .collect();
    let mut sorted_inputs: Vec<&RuleInput> = inputs.iter().collect();
    sorted_inputs.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    let rule_inputs: Vec<RuleInputRecord> = sorted_inputs
        .iter()
        .map(|input| RuleInputRecord {
            path: strings.id(&input.path),
            flags: u8::from(input.present)
                | (u8::from(input.global) << 1)
                | (u8::from(input.config) << 2)
                | (u8::from(input.home_rel) << 3),
            pad: [0; 3],
            size: input.size,
            mtime_ns: input.mtime_ns,
            ctime_ns: input.ctime_ns,
            device: input.device,
            inode: input.inode,
            hash_lo: input.hash as u64,
            hash_hi: (input.hash >> 64) as u64,
        })
        .collect();
    let files: Vec<FileRecord> = graph
        .files
        .iter()
        .map(|file| FileRecord {
            path: strings.id(&file.path),
            module: file.module,
            lines: file.lines,
            kib: file.kib,
            first_symbol: file.first_symbol,
            symbol_count: file.symbol_count,
            ambiguous: file.ambiguous,
            doc: strings.append(&file.doc),
            role: file.role as u8,
            file_type: file.file_type.map_or(0, |file_type| file_type as u8),
            entry: u8::from(file.entry),
            coverage: file.coverage as u8,
        })
        .collect();
    // Progressive release: the file facts are consumed. Freeing them here, instead of at
    // the end of build_records, keeps them out of the peak while the remaining records
    // and the string blob grow (TASK 223).
    drop(std::mem::take(&mut graph.files));
    let symbols: Vec<SymbolRecord> = graph
        .symbols
        .iter()
        .map(|symbol| {
            let prefix = symbol.qualified.strip_suffix(symbol.name.as_str());
            SymbolRecord {
                name: strings.id(&symbol.name),
                prefix: strings.id(prefix.unwrap_or(&symbol.qualified)),
                signature: strings.append(&symbol.signature),
                doc: strings.append(&symbol.doc),
                file: symbol.file,
                parent: symbol.parent,
                line: symbol.line,
                end_line: symbol.end_line,
                rank: symbol.rank,
                kind: symbol.kind as u8,
                flags: symbol.flags,
                exported: u8::from(symbol.exported),
                whole: u8::from(prefix.is_none()),
            }
        })
        .collect();
    drop(std::mem::take(&mut graph.symbols));
    let modules: Vec<ModuleRecord> = graph
        .modules
        .iter()
        .map(|module| ModuleRecord {
            name: strings.id(&module.name),
            files: module.files,
            symbols: module.symbols,
            layer: module.layer,
            cycle: module.cycle,
        })
        .collect();
    drop(std::mem::take(&mut graph.modules));
    let module_edges: Vec<ModuleEdgeRecord> = graph
        .module_edges
        .iter()
        .map(|edge| ModuleEdgeRecord {
            source: edge.source,
            target: edge.target,
            count: edge.count,
        })
        .collect();
    let externals: Vec<ExternalRecord> = graph
        .externals
        .iter()
        .map(|external| ExternalRecord {
            module: external.module,
            name: strings.id(&external.name),
            uses: external.uses,
        })
        .collect();
    drop(std::mem::take(&mut graph.externals));
    let envs: Vec<EnvRecord> = graph
        .envs
        .iter()
        .map(|env| EnvRecord {
            name: strings.id(&env.name),
            node: env.node,
            line: env.line,
            source: env.source,
        })
        .collect();
    let fields: Vec<FieldsRecord> = graph
        .fields
        .iter()
        .map(|fields| FieldsRecord {
            symbol: fields.symbol,
            names: strings.id(&fields
                .names
                .iter()
                .map(|name| name.token())
                .collect::<Vec<_>>()
                .join(",")),
        })
        .collect();
    drop(std::mem::take(&mut graph.fields));
    let export_aliases: Vec<[u32; 3]> = graph
        .export_aliases
        .iter()
        .map(|(file, alias, local)| [*file, strings.id(alias), strings.id(local)])
        .collect();
    let tokens: Vec<TokenRecord> = index
        .tokens
        .iter()
        .map(|(token, start, count)| TokenRecord {
            token: strings.id(token),
            start: *start,
            count: *count,
        })
        .collect();
    let sites: Vec<SiteRecord> = graph
        .sites
        .iter()
        .map(|(file, line, name, kind)| SiteRecord {
            name: strings.id(name),
            node: *file,
            line: *line,
            kind: *kind as u8,
            pad: [0; 3],
        })
        .collect();
    let members: Vec<[u32; 2]> = graph
        .members
        .iter()
        .map(|&(owner, member)| [owner, member])
        .collect();
    let stale: Vec<[u32; 3]> = graph
        .stale
        .iter()
        .map(|(node, line, text)| [*node, *line, strings.id(text)])
        .collect();
    let ambiguous: Vec<u32> = graph
        .ambiguous_names
        .iter()
        .map(|name| strings.id(name))
        .collect();
    let ambiguous_by_file: Vec<[u32; 2]> = graph
        .ambiguous_by_file
        .iter()
        .map(|&(file, name)| [file, strings.id(name.as_str())])
        .collect();
    let interface_groups: Vec<[u32; 2]> = graph
        .interface_groups
        .iter()
        .map(|&(part, canonical)| [part, canonical])
        .collect();
    let strings_blob = std::mem::take(&mut strings.blob);
    let strings_offsets = std::mem::take(&mut strings.offsets);
    drop(strings.ids);
    Built {
        strings_blob,
        strings_offsets,
        files,
        symbols,
        forward_offsets,
        forward,
        reverse_offsets,
        reverse,
        modules,
        module_edges,
        externals,
        envs,
        fields,
        export_aliases,
        tokens,
        sites,
        occurrence_groups,
        occurrences,
        postings: index.postings,
        lengths: index.lengths,
        averages: index.averages,
        members,
        stale,
        ambiguous,
        ambiguous_by_file,
        interface_groups,
        dir_fingerprints,
        rule_inputs,
    }
}

/// Contiguous symbol and file ranges per segment in the permuted numbering.
struct SegmentRanges {
    symbols: Vec<std::ops::Range<usize>>,
    files: Vec<std::ops::Range<usize>>,
}

/// Moves every item to its place: `order[new]` is the old position.
fn reordered<T>(items: Vec<T>, order: &[usize]) -> Vec<T> {
    let mut items: Vec<Option<T>> = items.into_iter().map(Some).collect();
    order.iter().filter_map(|&old| items[old].take()).collect()
}

/// Reorders files and symbols segment-major (by stable path hash) and remaps every node
/// reference. Each file's symbols stay contiguous (`first_symbol` is recomputed), so segment
/// ranges are contiguous in the new numbering and the symbol-first node numbering is preserved.
fn permute(mut graph: Graph) -> (Graph, SegmentRanges, Vec<u32>) {
    let symbol_count = graph.symbols.len();
    let file_segment: Vec<usize> = graph
        .files
        .iter()
        .map(|file| path_segment(&file.path))
        .collect();
    let mut file_order: Vec<usize> = (0..graph.files.len()).collect();
    file_order.sort_by(|&left, &right| {
        file_segment[left]
            .cmp(&file_segment[right])
            .then_with(|| graph.files[left].path.cmp(&graph.files[right].path))
    });
    let mut new_file = vec![0u32; graph.files.len()];
    for (position, &old) in file_order.iter().enumerate() {
        new_file[old] = position as u32;
    }
    // Symbols keep their extraction order inside each file: query code compares the
    // derived range of a file against the stored facts by offset.
    let mut new_dense = vec![0u32; symbol_count];
    let mut symbol_order: Vec<usize> = Vec::with_capacity(symbol_count);
    for &file in &file_order {
        let record = &graph.files[file];
        symbol_order.extend(
            record.first_symbol as usize..(record.first_symbol + record.symbol_count) as usize,
        );
    }
    for (position, &symbol) in symbol_order.iter().enumerate() {
        new_dense[symbol] = position as u32;
    }
    debug_assert_eq!(symbol_order.len(), symbol_count);
    let node = |old: u32| -> u32 {
        if (old as usize) < symbol_count {
            new_dense[old as usize]
        } else {
            symbol_count as u32 + new_file[old as usize - symbol_count]
        }
    };
    let segment_starts = |weights: &dyn Fn(usize) -> usize| -> Vec<std::ops::Range<usize>> {
        let mut starts = vec![0usize; STABLE_SEGMENTS + 1];
        for &file in &file_order {
            starts[file_segment[file] + 1] += weights(file);
        }
        for index in 1..=STABLE_SEGMENTS {
            starts[index] += starts[index - 1];
        }
        (0..STABLE_SEGMENTS)
            .map(|segment| starts[segment]..starts[segment + 1])
            .collect()
    };
    let seg_files = segment_starts(&|_| 1);
    let old_files_count: Vec<u32> = graph.files.iter().map(|file| file.symbol_count).collect();
    let seg_symbols = segment_starts(&|file| old_files_count[file] as usize);
    let mut first = 0u32;
    graph.files = reordered(std::mem::take(&mut graph.files), &file_order);
    for file in &mut graph.files {
        file.first_symbol = first;
        first += file.symbol_count;
    }
    graph.symbols = reordered(std::mem::take(&mut graph.symbols), &symbol_order);
    for symbol in &mut graph.symbols {
        symbol.file = new_file[symbol.file as usize];
        if symbol.parent != u32::MAX {
            symbol.parent = new_dense[symbol.parent as usize];
        }
    }
    for edge in graph.edges.iter_mut().chain(&mut graph.occurrences) {
        edge.source = node(edge.source);
        edge.target = node(edge.target);
    }
    crate::infra::alloc_stats::stage("permute-move");
    graph.occurrences.par_sort_unstable_by_key(|edge| {
        (
            edge.source,
            edge.target,
            edge.kind,
            edge.line,
            edge.byte,
            edge.owner,
            edge.confidence,
        )
    });
    graph.edges.par_sort_by_key(|edge| {
        (
            edge.source,
            edge.target,
            edge.kind,
            edge.confidence,
            edge.line,
        )
    });
    for site in &mut graph.sites {
        site.0 = node(site.0);
    }
    for env in &mut graph.envs {
        env.node = node(env.node);
    }
    for fields in &mut graph.fields {
        fields.symbol = new_dense[fields.symbol as usize];
    }
    for alias in &mut graph.export_aliases {
        alias.0 = new_file[alias.0 as usize];
    }
    graph.export_aliases.sort_by_key(|alias| alias.0);
    for pair in &mut graph.members {
        pair.0 = new_dense[pair.0 as usize];
        pair.1 = new_dense[pair.1 as usize];
    }
    graph.members.sort_unstable();
    for pair in &mut graph.interface_groups {
        pair.0 = new_dense[pair.0 as usize];
        pair.1 = new_dense[pair.1 as usize];
    }
    graph.interface_groups.sort_unstable_by_key(|pair| pair.0);
    for entry in &mut graph.stale {
        entry.0 = node(entry.0);
    }
    for entry in &mut graph.ambiguous_by_file {
        entry.0 = new_file[entry.0 as usize];
    }
    (
        graph,
        SegmentRanges {
            symbols: seg_symbols,
            files: seg_files,
        },
        new_file,
    )
}

/// Serializes the graph into an image container: global sections plus per-segment
/// symbol and adjacency sections, handed to `sink`.
pub fn build_image<R>(
    graph: Graph,
    surface_hashes: &[u64],
    dir_fingerprints: &[DirFingerprint],
    rule_inputs: &[RuleInput],
    reuse: Option<&search_reuse::Reuse<'_>>,
    sink: impl FnOnce(&[&[u8]]) -> R,
) -> R {
    let symbol_count = graph.symbols.len();
    let file_count = graph.files.len();
    let (graph, ranges, new_file) = permute(graph);
    crate::infra::alloc_stats::stage("derive-permute");
    let mut hashes = vec![0u64; file_count];
    if surface_hashes.len() == file_count {
        for (old, &hash) in surface_hashes.iter().enumerate() {
            hashes[new_file[old] as usize] = hash;
        }
    }
    let changed: Vec<u32> = reuse
        .iter()
        .flat_map(|reuse| &reuse.changed)
        .map(|&file| new_file[file as usize])
        .collect();
    let reuse = reuse.map(|reuse| (reuse.old, &changed[..]));
    let built = build_records(graph, dir_fingerprints, rule_inputs, reuse);
    crate::infra::alloc_stats::stage("derive-records");
    let mut sections: Vec<&[u8]> = vec![&[]; section::IMAGE_COUNT];
    sections[section::STRINGS] = &built.strings_blob;
    sections[section::STRING_OFFSETS] = bytemuck::cast_slice(&built.strings_offsets);
    sections[section::FILES] = bytemuck::cast_slice(&built.files);
    sections[section::MODULES] = bytemuck::cast_slice(&built.modules);
    sections[section::MODULE_EDGES] = bytemuck::cast_slice(&built.module_edges);
    sections[section::EXTERNALS] = bytemuck::cast_slice(&built.externals);
    sections[section::ENVS] = bytemuck::cast_slice(&built.envs);
    sections[section::FIELDS] = bytemuck::cast_slice(&built.fields);
    sections[section::EXPORT_ALIASES] = bytemuck::cast_slice(&built.export_aliases);
    sections[section::TOKENS] = bytemuck::cast_slice(&built.tokens);
    sections[section::SITES] = bytemuck::cast_slice(&built.sites);
    sections[section::OCCURRENCE_GROUPS] = bytemuck::cast_slice(&built.occurrence_groups);
    sections[section::OCCURRENCES] = &built.occurrences;
    sections[section::POSTINGS] = &built.postings;
    sections[section::LENGTHS] = bytemuck::cast_slice(&built.lengths);
    sections[section::AVERAGES] = bytemuck::cast_slice(&built.averages);
    sections[section::MEMBERS] = bytemuck::cast_slice(&built.members);
    sections[section::STALE] = bytemuck::cast_slice(&built.stale);
    sections[section::AMBIGUOUS] = bytemuck::cast_slice(&built.ambiguous);
    sections[section::SURFACE_HASHES] = bytemuck::cast_slice(&hashes);
    sections[section::AMBIGUOUS_BY_FILE] = bytemuck::cast_slice(&built.ambiguous_by_file);
    sections[section::DIR_FINGERPRINTS] = bytemuck::cast_slice(&built.dir_fingerprints);
    sections[section::RULE_INPUTS] = bytemuck::cast_slice(&built.rule_inputs);
    sections[section::INTERFACE_GROUPS] = bytemuck::cast_slice(&built.interface_groups);
    // Rebased per-segment offset arrays and concatenated incoming records, built before
    // any section borrows them.
    struct SegmentData {
        out_symbol_offsets: Vec<u32>,
        out_file_offsets: Vec<u32>,
        incoming: Vec<EdgeRecord>,
        incoming_offsets: Vec<u32>,
    }
    let mut segment_data: Vec<SegmentData> = Vec::with_capacity(STABLE_SEGMENTS);
    for segment in 0..STABLE_SEGMENTS {
        let symbols = &ranges.symbols[segment];
        let files = &ranges.files[segment];
        let file_nodes = symbol_count + files.start..symbol_count + files.end;
        let symbol_base = built.forward_offsets[symbols.start];
        let out_symbol_offsets: Vec<u32> = built.forward_offsets[symbols.start..=symbols.end]
            .iter()
            .map(|&value| value - symbol_base)
            .collect();
        let file_base = built.forward_offsets[file_nodes.start];
        let out_file_offsets: Vec<u32> = built.forward_offsets[file_nodes.start..=file_nodes.end]
            .iter()
            .map(|&value| value - file_base)
            .collect();
        let incoming_base = built.reverse_offsets[symbols.start];
        let mut incoming: Vec<EdgeRecord> = Vec::with_capacity(
            (built.reverse_offsets[symbols.end] - incoming_base
                + built.reverse_offsets[file_nodes.end]
                - built.reverse_offsets[file_nodes.start]) as usize,
        );
        incoming.extend_from_slice(
            &built.reverse[incoming_base as usize..built.reverse_offsets[symbols.end] as usize],
        );
        incoming.extend_from_slice(
            &built.reverse[built.reverse_offsets[file_nodes.start] as usize
                ..built.reverse_offsets[file_nodes.end] as usize],
        );
        let mut incoming_offsets: Vec<u32> = built.reverse_offsets[symbols.start..=symbols.end]
            .iter()
            .map(|&value| value - incoming_base)
            .collect();
        let split = incoming_offsets.last().copied().unwrap_or(0);
        let file_incoming_base = built.reverse_offsets[file_nodes.start];
        incoming_offsets.extend(
            built.reverse_offsets[file_nodes.start + 1..=file_nodes.end]
                .iter()
                .map(|&value| split + (value - file_incoming_base)),
        );
        segment_data.push(SegmentData {
            out_symbol_offsets,
            out_file_offsets,
            incoming,
            incoming_offsets,
        });
    }
    for (segment, data) in segment_data.iter().enumerate() {
        let symbols = &ranges.symbols[segment];
        let files = &ranges.files[segment];
        let at = |kind: usize| section::segment_section(segment, kind);
        sections[at(section::SEG_SYMBOLS)] = bytemuck::cast_slice(&built.symbols[symbols.clone()]);
        sections[at(section::SEG_OUT_SYMBOL_OFFSETS)] =
            bytemuck::cast_slice(&data.out_symbol_offsets);
        let symbol_base = built.forward_offsets[symbols.start];
        sections[at(section::SEG_OUT_SYMBOLS)] = bytemuck::cast_slice(
            &built.forward[symbol_base as usize..built.forward_offsets[symbols.end] as usize],
        );
        let file_nodes = symbol_count + files.start..symbol_count + files.end;
        sections[at(section::SEG_OUT_FILE_OFFSETS)] = bytemuck::cast_slice(&data.out_file_offsets);
        let file_base = built.forward_offsets[file_nodes.start];
        sections[at(section::SEG_OUT_FILES)] = bytemuck::cast_slice(
            &built.forward[file_base as usize..built.forward_offsets[file_nodes.end] as usize],
        );
        sections[at(section::SEG_INCOMING)] = bytemuck::cast_slice(&data.incoming);
        sections[at(section::SEG_INCOMING_OFFSETS)] = bytemuck::cast_slice(&data.incoming_offsets);
    }
    sink(&sections)
}

/// Existing CSR padding holds a one-based byte (zero means unavailable).
/// Only repeated groups, large offsets and file loads with a local owner
/// need an external record. Both traversal directions share that record.
const EXTENDED: u16 = u16::MAX;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct OccurrenceGroup {
    source: u32,
    target: u32,
    // Low byte is the kind. The upper 56 bits address the encoded stream.
    offset_kind: u64,
}

impl OccurrenceGroup {
    fn key(&self) -> (u32, u32, u8) {
        (self.source, self.target, self.offset_kind as u8)
    }

    fn offset(&self) -> usize {
        (self.offset_kind >> 8) as usize
    }
}

fn encode_occurrences(graph: &Graph) -> (Vec<u16>, Vec<OccurrenceGroup>, Vec<u8>) {
    let mut codes = Vec::with_capacity(graph.edges.len());
    let mut groups = Vec::new();
    let mut encoded = Encoder::default();
    let key = |edge: &Edge| (edge.source, edge.target, edge.kind);
    let mut repeats = graph
        .occurrences
        .chunk_by(|a, b| key(a) == key(b))
        .peekable();
    for edge in &graph.edges {
        let sites = if let Some(group) = repeats.next_if(|group| key(&group[0]) == key(edge)) {
            group
        } else {
            let code = edge.byte.wrapping_add(1);
            if edge.owner == 0 && code < u32::from(EXTENDED) {
                codes.push(code as u16);
                continue;
            }
            std::slice::from_ref(edge)
        };
        codes.push(EXTENDED);
        groups.push(OccurrenceGroup {
            source: edge.source,
            target: edge.target,
            offset_kind: ((encoded.bytes.len() as u64) << 8) | edge.kind as u64,
        });
        encoded.var_usize(sites.len());
        let (mut line, mut byte) = (0, 0);
        for site in sites {
            let flags = u64::from(site.confidence == Confidence::Inferred)
                | (u64::from(site.owner != 0) << 1);
            encoded.var((u64::from(site.line - line) << 2) | flags);
            encoded.signed(i64::from(site.byte) - i64::from(byte));
            if site.owner != 0 {
                encoded.var_u32(site.owner);
            }
            line = site.line;
            byte = site.byte;
        }
    }
    (codes, groups, encoded.bytes)
}

/// CSR adjacency by counting sort: `graph.edges` is sorted by source, and a stable placement
/// by target keeps the reverse lists in source order.
fn adjacency(
    nodes: usize,
    graph: &Graph,
    positions: &[u16],
    reverse: bool,
) -> (Vec<u32>, Vec<EdgeRecord>) {
    let mut offsets = vec![0u32; nodes + 1];
    for edge in &graph.edges {
        let from = if reverse { edge.target } else { edge.source };
        offsets[from as usize + 1] += 1;
    }
    for index in 1..offsets.len() {
        offsets[index] += offsets[index - 1];
    }
    let mut cursor: Vec<u32> = offsets[..nodes].to_vec();
    let mut records = vec![EdgeRecord::zeroed(); graph.edges.len()];
    for (edge, &position) in graph.edges.iter().zip(positions) {
        let (from, to) = if reverse {
            (edge.target, edge.source)
        } else {
            (edge.source, edge.target)
        };
        let slot = &mut cursor[from as usize];
        records[*slot as usize] = EdgeRecord {
            node: to,
            line: edge.line,
            kind: edge.kind as u8,
            confidence: edge.confidence as u8,
            position,
        };
        *slot += 1;
    }
    (offsets, records)
}

/// Caller and user names kept per symbol for the `used_by` search field.
const USED_BY_NAMES: usize = 16;

struct SearchIndex<'a> {
    tokens: Vec<(&'a str, u32, u32)>,
    postings: Vec<u8>,
    lengths: Vec<LengthRecord>,
    averages: [f32; FIELDS],
}

/// Tokens with start and count, and their encoded postings.
type EncodedPart = (Vec<(&'static str, u32, u32)>, Vec<u8>);

fn token_part(token: &str) -> usize {
    token
        .as_bytes()
        .first()
        .map_or(0, |byte| usize::from(*byte))
}

fn used_by_names(graph: &Graph, wanted: impl Fn(usize) -> bool) -> Vec<String> {
    let symbol_count = graph.symbols.len();
    // Names of the callers and users of each symbol, distinct, at most USED_BY_NAMES.
    let mut used_by: Vec<String> = vec![String::new(); symbol_count];
    for edge in &graph.edges {
        let (source, target) = (edge.source as usize, edge.target as usize);
        if !matches!(edge.kind, EdgeKind::Calls | EdgeKind::Uses)
            || source >= symbol_count
            || target >= symbol_count
            || source == target
            || !wanted(target)
            || crate::domain::graph::is_selector(&graph.symbols[target].name)
        {
            continue;
        }
        let names = &mut used_by[target];
        let name = &graph.symbols[source].name;
        if names.split(' ').count() < USED_BY_NAMES && !names.split(' ').any(|known| known == name)
        {
            if !names.is_empty() {
                names.push(' ');
            }
            names.push_str(name);
        }
    }
    used_by
}

/// Postings of one node range: tokens with the end of their postings, flat and exactly sized.
struct Chunk {
    tokens: Vec<(Name, u32)>,
    postings: Vec<PostingRecord>,
}

impl Chunk {
    fn postings(&self, token: usize) -> &[PostingRecord] {
        let start = token
            .checked_sub(1)
            .map_or(0, |previous| self.tokens[previous].1);
        &self.postings[start as usize..self.tokens[token].1 as usize]
    }
}

/// Per-worker buffers of the search index, reused for every chunk.
#[derive(Default)]
struct ChunkBuilder {
    tokens: ChunkTokens,
    buffer: String,
}

#[derive(Default)]
struct ChunkTokens {
    ids: FastMap<Name, u32>,
    /// Per token id: its name, and its latest posting in `postings`.
    names: Vec<(Name, u32)>,
    /// Token id and posting, in node order.
    postings: Vec<(u32, PostingRecord)>,
}

impl ChunkTokens {
    fn add(&mut self, token: &str, node: u32, field: usize) {
        let id = match self.ids.get(token) {
            Some(&id) => id,
            None => {
                let name = Name::new(token);
                let id = self.names.len() as u32;
                self.ids.insert(name, id);
                self.names.push((name, u32::MAX));
                id
            }
        };
        let latest = self.names[id as usize].1 as usize;
        if let Some((_, last)) = self.postings.get_mut(latest)
            && last.node == node
        {
            last.add(field);
            return;
        }
        let mut posting = PostingRecord { node, packed: 0 };
        posting.add(field);
        self.names[id as usize].1 = self.postings.len() as u32;
        self.postings.push((id, posting));
    }

    /// The chunk's postings grouped by token by a stable counting sort; the buffers stay for the
    /// next chunk.
    fn finish(&mut self) -> Chunk {
        let mut ends = vec![0u32; self.names.len()];
        for (id, _) in &self.postings {
            ends[*id as usize] += 1;
        }
        let mut total = 0;
        for end in &mut ends {
            total += *end;
            *end = total;
        }
        let tokens = self
            .names
            .iter()
            .zip(&ends)
            .map(|(name, end)| (name.0, *end))
            .collect();
        let mut postings = vec![PostingRecord { node: 0, packed: 0 }; self.postings.len()];
        for (id, posting) in self.postings.iter().rev() {
            let end = &mut ends[*id as usize];
            *end -= 1;
            postings[*end as usize] = *posting;
        }
        self.ids.clear();
        self.names.clear();
        self.postings.clear();
        Chunk { tokens, postings }
    }
}

/// Tokenizes one node's fields into the chunk builder and counts them per field. Body terms are
/// stored as normalized tokens (src/extract/terms.rs).
fn tokenize_fields(
    fields: &[&str; FIELDS],
    node: u32,
    builder: &mut ChunkBuilder,
    record: &mut LengthRecord,
) {
    for (field, text) in fields.iter().enumerate() {
        let mut count = 0u8;
        let tokens = &mut builder.tokens;
        let mut add = |token: &str| {
            if field != search::BODY || !token.starts_with(search::LOCAL_PREFIX) {
                count = count.saturating_add(1);
            }
            tokens.add(token, node, field);
        };
        if field == search::BODY || field == search::TEXT {
            text.split(' ')
                .filter(|token| !token.is_empty())
                .for_each(&mut add);
        } else {
            search::for_each_token(text, &mut builder.buffer, add);
        }
        record.lengths[field] = count;
    }
}

fn tokenize_symbol(
    symbol: &GraphSymbol,
    used_by: &str,
    node: u32,
    builder: &mut ChunkBuilder,
    record: &mut LengthRecord,
) {
    // `mod name;` declarations repeat the module file's own path match.
    if symbol.kind == SymKind::Mod && symbol.line == symbol.end_line {
        return;
    }
    let parent = symbol
        .qualified
        .strip_suffix(symbol.name.as_str())
        .unwrap_or_default();
    let mut fields = [""; FIELDS];
    fields[search::NAME] = &symbol.name;
    fields[search::PARENT] = parent;
    fields[search::SIGNATURE] = &symbol.signature;
    fields[search::DOC] = &symbol.doc;
    let field = if symbol.kind == SymKind::Heading {
        search::TEXT
    } else {
        search::BODY
    };
    fields[field] = &symbol.terms;
    fields[search::USED_BY] = used_by;
    tokenize_fields(&fields, node, builder, record);
}

fn tokenize_file(
    file: &GraphFile,
    node: u32,
    builder: &mut ChunkBuilder,
    record: &mut LengthRecord,
) {
    let mut fields = [""; FIELDS];
    fields[search::NAME] = file.path.rsplit('/').next().unwrap_or(&file.path);
    fields[search::PATH] = &file.path;
    fields[search::DOC] = &file.doc;
    // Config key paths and env names weigh like a signature.
    fields[search::SIGNATURE] = &file.keys;
    fields[search::BODY] = &file.terms;
    tokenize_fields(&fields, node, builder, record);
}

/// Mean token count per field over all nodes.
fn averages(lengths: &[LengthRecord]) -> [f32; FIELDS] {
    let mut averages = [1f32; FIELDS];
    if lengths.is_empty() {
        return averages;
    }
    for (field, average) in averages.iter_mut().enumerate() {
        let total: u64 = lengths
            .iter()
            .map(|record| u64::from(record.lengths[field]))
            .sum();
        *average = (total as f32 / lengths.len() as f32).max(0.01);
    }
    averages
}

fn encode_posting(encoder: &mut Encoder, posting: PostingRecord, previous: u32) {
    posting_code::encode(encoder, posting.node - previous, posting.packed);
}

fn search_index(graph: &mut Graph, used_by: &[String]) -> SearchIndex<'static> {
    let nodes = graph.node_count();
    let symbol_count = graph.symbols.len();
    const CHUNK: usize = 4096;
    // Symbols in node order, then files: each chunk frees its terms right after tokenizing
    // (terms are search-only input), so they leave the derive-search peak progressively
    // instead of after the whole index is built (TASK 223).
    let mut chunk_results: Vec<(Chunk, Vec<LengthRecord>)> =
        Vec::with_capacity(nodes.div_ceil(CHUNK));
    let mut symbol_chunks: Vec<(usize, Chunk, Vec<LengthRecord>)> = graph
        .symbols
        .par_chunks_mut(CHUNK)
        .enumerate()
        .map_init(ChunkBuilder::default, |builder, (chunk_index, symbols)| {
            let base = chunk_index * CHUNK;
            let mut lengths = Vec::with_capacity(symbols.len());
            for (offset, symbol) in symbols.iter_mut().enumerate() {
                let node = base + offset;
                let mut record = LengthRecord {
                    lengths: [0; FIELDS],
                };
                tokenize_symbol(symbol, &used_by[node], node as u32, builder, &mut record);
                lengths.push(record);
                symbol.terms = String::new();
            }
            (chunk_index, builder.tokens.finish(), lengths)
        })
        .collect();
    symbol_chunks.sort_unstable_by_key(|(index, _, _)| *index);
    chunk_results.extend(
        symbol_chunks
            .into_iter()
            .map(|(_, chunk, lengths)| (chunk, lengths)),
    );
    let mut file_chunks: Vec<(usize, Chunk, Vec<LengthRecord>)> = graph
        .files
        .par_chunks_mut(CHUNK)
        .enumerate()
        .map_init(ChunkBuilder::default, |builder, (chunk_index, files)| {
            let base = symbol_count + chunk_index * CHUNK;
            let mut lengths = Vec::with_capacity(files.len());
            for (offset, file) in files.iter_mut().enumerate() {
                let node = base + offset;
                let mut record = LengthRecord {
                    lengths: [0; FIELDS],
                };
                tokenize_file(file, node as u32, builder, &mut record);
                lengths.push(record);
                file.terms = String::new();
            }
            (chunk_index, builder.tokens.finish(), lengths)
        })
        .collect();
    file_chunks.sort_unstable_by_key(|(index, _, _)| *index);
    chunk_results.extend(
        file_chunks
            .into_iter()
            .map(|(_, chunk, lengths)| (chunk, lengths)),
    );
    let mut lengths: Vec<LengthRecord> = Vec::with_capacity(nodes);
    let mut chunks = Vec::with_capacity(chunk_results.len());
    for (chunk, chunk_lengths) in chunk_results {
        lengths.extend(chunk_lengths);
        chunks.push(chunk);
    }
    for symbol in 0..symbol_count {
        let file_node = symbol_count + graph.symbols[symbol].file as usize;
        lengths[symbol].lengths[search::PATH] = lengths[file_node].lengths[search::PATH];
    }
    // One sorted token list; tokens split by first byte encode alone and concatenate. Chunks cover
    // ascending node ranges, so a token's chunks in order keep its postings sorted by node.
    let mut pieces: Vec<(Name, u32, u32)> = chunks
        .iter()
        .enumerate()
        .flat_map(|(chunk_index, chunk)| {
            chunk
                .tokens
                .iter()
                .enumerate()
                .map(move |(token, (name, _))| (*name, chunk_index as u32, token as u32))
        })
        .collect();
    pieces.par_sort_unstable_by(|left, right| {
        left.0
            .as_str()
            .cmp(right.0.as_str())
            .then(left.1.cmp(&right.1))
    });
    let parts: Vec<&[(Name, u32, u32)]> = pieces
        .chunk_by(|left, right| token_part(&left.0) == token_part(&right.0))
        .collect();
    let encoded: Vec<EncodedPart> = parts
        .into_par_iter()
        .map(|pieces| {
            let mut tokens = Vec::new();
            let mut encoder = Encoder::default();
            for run in pieces.chunk_by(|left, right| left.0 == right.0) {
                let start = encoder.bytes.len() as u32;
                let mut count = 0;
                let mut previous = 0;
                for &(_, chunk, token) in run {
                    let chunk = &chunks[chunk as usize];
                    for posting in chunk.postings(token as usize) {
                        count += 1;
                        encode_posting(&mut encoder, *posting, previous);
                        previous = posting.node;
                    }
                }
                tokens.push((run[0].0.as_str(), start, count));
            }
            (tokens, encoder.bytes)
        })
        .collect();
    drop(pieces);
    drop(chunks);
    let mut tokens = Vec::with_capacity(encoded.iter().map(|(tokens, _)| tokens.len()).sum());
    let mut encoder = Encoder::default();
    encoder
        .bytes
        .reserve_exact(encoded.iter().map(|(_, bytes)| bytes.len()).sum());
    for (part, bytes) in encoded {
        let base = encoder.bytes.len() as u32;
        tokens.extend(
            part.into_iter()
                .map(|(token, start, count)| (token, base + start, count)),
        );
        encoder.bytes.extend_from_slice(&bytes);
    }
    SearchIndex {
        tokens,
        postings: encoder.bytes,
        averages: averages(&lengths),
        lengths,
    }
}

/// Read-only view of a mapped `derived` file.
/// Contiguous symbol and file ranges of one segment in the global numbering.
struct SegRange {
    symbols: std::ops::Range<usize>,
    files: std::ops::Range<usize>,
}

pub struct Derived {
    container: Container,
    ranges: Vec<SegRange>,
    symbol_total: usize,
}

impl Derived {
    pub fn open(container: Container) -> Option<Self> {
        let image = container.kind() == Kind::Image;
        let mut derived = Self {
            container,
            ranges: Vec::new(),
            symbol_total: 0,
        };
        if image {
            derived.ranges = derived.build_ranges()?;
            derived.symbol_total = derived.ranges.last().map_or(0, |range| range.symbols.end);
        } else {
            derived.symbol_total = derived.slice::<SymbolRecord>(section::SYMBOLS).len();
        }
        // Validate every typed section once; accessors then cast without failure paths.
        let valid = derived.cast::<u32>(section::STRING_OFFSETS).is_some()
            && derived.cast::<FileRecord>(section::FILES).is_some()
            && derived.cast::<SymbolRecord>(section::SYMBOLS).is_some()
            && derived.cast::<u32>(section::FORWARD_OFFSETS).is_some()
            && derived.cast::<EdgeRecord>(section::FORWARD).is_some()
            && derived.cast::<u32>(section::REVERSE_OFFSETS).is_some()
            && derived.cast::<EdgeRecord>(section::REVERSE).is_some()
            && derived.cast::<ModuleRecord>(section::MODULES).is_some()
            && derived
                .cast::<ModuleEdgeRecord>(section::MODULE_EDGES)
                .is_some()
            && derived.cast::<ExternalRecord>(section::EXTERNALS).is_some()
            && derived.cast::<EnvRecord>(section::ENVS).is_some()
            && derived.cast::<SiteRecord>(section::SITES).is_some()
            && derived
                .cast::<OccurrenceGroup>(section::OCCURRENCE_GROUPS)
                .is_some()
            && derived.cast::<FieldsRecord>(section::FIELDS).is_some()
            && derived.cast::<[u32; 3]>(section::EXPORT_ALIASES).is_some()
            && derived.cast::<TokenRecord>(section::TOKENS).is_some()
            && derived.cast::<LengthRecord>(section::LENGTHS).is_some()
            && derived
                .cast::<f32>(section::AVERAGES)
                .is_some_and(|averages| averages.len() == FIELDS)
            && derived.cast::<[u32; 2]>(section::MEMBERS).is_some()
            && derived.cast::<[u32; 3]>(section::STALE).is_some()
            && derived.cast::<u32>(section::AMBIGUOUS).is_some()
            && derived
                .cast::<[u32; 2]>(section::INTERFACE_GROUPS)
                .is_some()
            && derived.container.section_count()
                == if image {
                    section::IMAGE_COUNT
                } else {
                    section::COUNT
                }
            && (image
                || (derived.forward_offsets().len() == derived.node_count() + 1
                    && derived.reverse_offsets().len() == derived.node_count() + 1))
            && derived.lengths().len() == derived.node_count()
            && derived.verify_open_sections()
            && derived.valid_interface_groups();
        valid.then_some(derived)
    }

    fn cast<T: Pod>(&self, index: usize) -> Option<&[T]> {
        bytemuck::try_cast_slice(self.container.section(index)).ok()
    }

    fn slice<T: Pod>(&self, index: usize) -> &[T] {
        self.cast(index).unwrap_or_default()
    }

    fn seg_cast<T: Pod>(&self, segment: usize, kind: usize) -> Option<&[T]> {
        bytemuck::try_cast_slice(
            self.container
                .section(section::segment_section(segment, kind)),
        )
        .ok()
    }

    fn is_image(&self) -> bool {
        self.container.kind() == Kind::Image
    }

    /// Segment ranges from section lengths, validating every segment cast once.
    fn build_ranges(&self) -> Option<Vec<SegRange>> {
        let mut ranges = Vec::with_capacity(STABLE_SEGMENTS);
        let mut symbols = 0usize;
        let mut files = 0usize;
        for segment in 0..STABLE_SEGMENTS {
            let part = self.seg_cast::<SymbolRecord>(segment, section::SEG_SYMBOLS)?;
            let out_symbols = self.seg_cast::<u32>(segment, section::SEG_OUT_SYMBOL_OFFSETS)?;
            if out_symbols.len() != part.len() + 1
                || self
                    .seg_cast::<EdgeRecord>(segment, section::SEG_OUT_SYMBOLS)?
                    .len()
                    != *out_symbols.last()? as usize
            {
                return None;
            }
            let out_files = self.seg_cast::<u32>(segment, section::SEG_OUT_FILE_OFFSETS)?;
            let file_count = out_files.len().checked_sub(1)?;
            if self
                .seg_cast::<EdgeRecord>(segment, section::SEG_OUT_FILES)?
                .len()
                != *out_files.last()? as usize
            {
                return None;
            }
            let incoming = self.seg_cast::<u32>(segment, section::SEG_INCOMING_OFFSETS)?;
            if incoming.len() != part.len() + file_count + 1
                || self
                    .seg_cast::<EdgeRecord>(segment, section::SEG_INCOMING)?
                    .len()
                    != *incoming.last()? as usize
            {
                return None;
            }
            ranges.push(SegRange {
                symbols: symbols..symbols + part.len(),
                files: files..files + file_count,
            });
            symbols += part.len();
            files += file_count;
        }
        if files != self.slice::<FileRecord>(section::FILES).len() {
            return None;
        }
        Some(ranges)
    }

    fn segment_of(&self, node: usize, symbols: bool) -> usize {
        let key = |range: &SegRange| {
            if symbols {
                range.symbols.end
            } else {
                range.files.end
            }
        };
        self.ranges.partition_point(|range| key(range) <= node)
    }

    /// Block-verifies the sections every query reads at open: the global tables
    /// (not the string blob or postings, verified on use) and the segment symbol
    /// sections. Segment adjacency verifies on access.
    fn verify_open_sections(&self) -> bool {
        use section::SEG_SYMBOLS as SYMBOLS_BY_SEGMENT;
        const GLOBALS: [usize; 17] = [
            section::OCCURRENCE_GROUPS,
            section::STRING_OFFSETS,
            section::FILES,
            section::MODULES,
            section::MODULE_EDGES,
            section::EXTERNALS,
            section::ENVS,
            section::SITES,
            section::FIELDS,
            section::EXPORT_ALIASES,
            section::TOKENS,
            section::LENGTHS,
            section::AVERAGES,
            section::MEMBERS,
            section::STALE,
            section::AMBIGUOUS,
            section::INTERFACE_GROUPS,
        ];
        if !GLOBALS.iter().all(|&index| {
            self.container
                .verify_range(index, 0..self.container.section(index).len())
        }) {
            return false;
        }
        if self.is_image() {
            (0..STABLE_SEGMENTS).all(|segment| {
                let index = section::segment_section(segment, SYMBOLS_BY_SEGMENT);
                self.container
                    .verify_range(index, 0..self.container.section(index).len())
            })
        } else {
            self.container.verify_range(
                section::SYMBOLS,
                0..self.container.section(section::SYMBOLS).len(),
            )
        }
    }

    pub fn string(&self, id: u32) -> &str {
        let entry = id as usize * 4;
        if !self
            .container
            .verify_range(section::STRING_OFFSETS, entry..entry + 8)
        {
            return "";
        }
        let offsets = self.slice::<u32>(section::STRING_OFFSETS);
        let (Some(&start), Some(&end)) = (offsets.get(id as usize), offsets.get(id as usize + 1))
        else {
            return "";
        };
        if !self
            .container
            .verify_range(section::STRINGS, start as usize..end as usize)
        {
            return "";
        }
        let blob = self.container.section(section::STRINGS);
        blob.get(start as usize..end as usize)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .unwrap_or_default()
    }

    pub fn files(&self) -> &[FileRecord] {
        self.slice(section::FILES)
    }

    /// Per-file surface hashes in permuted file order (TASK 217).
    pub fn surface_hashes(&self) -> &[u64] {
        self.slice(section::SURFACE_HASHES)
    }

    /// (permuted file, name string id) pairs, before the global sort and dedup.
    pub fn ambiguous_by_file(&self) -> &[[u32; 2]] {
        self.slice(section::AMBIGUOUS_BY_FILE)
    }

    /// Per-directory bulk-listing fingerprints, sorted by path (TASK 232).
    pub fn dir_fingerprints(&self) -> &[DirFpRecord] {
        self.slice(section::DIR_FINGERPRINTS)
    }

    /// Consulted rule files, sorted by path (TASK 232).
    pub fn rule_inputs(&self) -> &[RuleInputRecord] {
        self.slice(section::RULE_INPUTS)
    }

    /// Block-verifies every section a reconstruction reads for `segments`
    /// (plus the global file/site/stale/name tables); any mismatch sends the
    /// refresh down the full path instead of trusting degraded accessor results.
    pub fn verify_reconstruction_sections(&self, segments: &[usize]) -> bool {
        let mut sections: Vec<usize> = vec![
            section::FILES,
            section::SURFACE_HASHES,
            section::AMBIGUOUS_BY_FILE,
            section::OCCURRENCE_GROUPS,
            section::OCCURRENCES,
            section::SITES,
            section::STALE,
        ];
        for &segment in segments {
            sections.extend([
                section::segment_section(segment, section::SEG_OUT_SYMBOLS),
                section::segment_section(segment, section::SEG_OUT_SYMBOL_OFFSETS),
                section::segment_section(segment, section::SEG_OUT_FILES),
                section::segment_section(segment, section::SEG_OUT_FILE_OFFSETS),
            ]);
        }
        sections.iter().all(|&index| {
            let len = self.container.section(index).len();
            self.container.verify_range(index, 0..len)
        })
    }

    /// Checksums of what [`search_reuse`] copies.
    fn verify_search_sections(&self) -> bool {
        [
            section::STRINGS,
            section::STRING_OFFSETS,
            section::TOKENS,
            section::POSTINGS,
            section::LENGTHS,
        ]
        .iter()
        .all(|&index| {
            let len = self.container.section(index).len();
            self.container.verify_range(index, 0..len)
        })
    }

    /// All symbols in dense order, chained from the segment sections without copying.
    pub fn symbols_iter(&self) -> impl Iterator<Item = &SymbolRecord> + '_ {
        let parts: Vec<&[SymbolRecord]> = if self.is_image() {
            (0..STABLE_SEGMENTS)
                .map(|segment| {
                    self.seg_cast::<SymbolRecord>(segment, section::SEG_SYMBOLS)
                        .unwrap_or_default()
                })
                .collect()
        } else {
            vec![self.slice(section::SYMBOLS)]
        };
        parts.into_iter().flatten()
    }

    /// Symbols that pass, in dense order; the segments are looked through in parallel.
    pub fn symbols_where(&self, pass: impl Fn(&SymbolRecord) -> bool + Sync) -> Vec<u32> {
        if !self.is_image() {
            return (0u32..)
                .zip(self.symbols_iter())
                .filter(|(_, symbol)| pass(symbol))
                .map(|(node, _)| node)
                .collect();
        }
        (0..STABLE_SEGMENTS)
            .into_par_iter()
            .flat_map_iter(|segment| {
                let symbols = self
                    .seg_cast::<SymbolRecord>(segment, section::SEG_SYMBOLS)
                    .unwrap_or_default();
                let first = self.ranges[segment].symbols.start as u32;
                let pass = &pass;
                (first..)
                    .zip(symbols)
                    .filter(move |(_, symbol)| pass(symbol))
                    .map(|(node, _)| node)
            })
            .collect()
    }

    /// One symbol by global dense index, read from its segment without materializing.
    pub fn symbol_at(&self, node: usize) -> Option<&SymbolRecord> {
        if !self.is_image() {
            return self.slice::<SymbolRecord>(section::SYMBOLS).get(node);
        }
        if node >= self.symbol_total {
            return None;
        }
        let segment = self.segment_of(node, true);
        let range = &self.ranges[segment];
        self.seg_cast::<SymbolRecord>(segment, section::SEG_SYMBOLS)?
            .get(node - range.symbols.start)
    }

    pub fn symbol_count(&self) -> usize {
        self.symbol_total
    }

    pub fn node_count(&self) -> usize {
        self.files().len() + self.symbol_total
    }

    fn forward_offsets(&self) -> &[u32] {
        self.slice(section::FORWARD_OFFSETS)
    }

    fn reverse_offsets(&self) -> &[u32] {
        self.slice(section::REVERSE_OFFSETS)
    }

    fn forward_records(&self) -> &[EdgeRecord] {
        self.slice(section::FORWARD)
    }

    fn reverse_records(&self) -> &[EdgeRecord] {
        self.slice(section::REVERSE)
    }

    /// Segment adjacency slice with block verification of the offset pair and the
    /// records it addresses; empty when verification fails.
    fn verified_segment_slice<'a>(
        &self,
        records_section: usize,
        records: &'a [EdgeRecord],
        offsets_section: usize,
        offsets: &[u32],
        local: usize,
    ) -> &'a [EdgeRecord] {
        if !self
            .container
            .verify_range(offsets_section, local * 4..local * 4 + 8)
        {
            return &[];
        }
        let (Some(&start), Some(&end)) = (offsets.get(local), offsets.get(local + 1)) else {
            return &[];
        };
        let record_bytes = std::mem::size_of::<EdgeRecord>();
        if !self.container.verify_range(
            records_section,
            start as usize * record_bytes..end as usize * record_bytes,
        ) {
            return &[];
        }
        segment_slice(records, offsets, local)
    }

    /// Outgoing edges of a node (`node` field = target).
    pub fn outgoing(&self, node: u32) -> &[EdgeRecord] {
        if self.is_image() {
            let node = node as usize;
            if node >= self.node_count() {
                return &[];
            }
            let (segment, local, records_kind, offsets_kind) = if node < self.symbol_total {
                let segment = self.segment_of(node, true);
                (
                    segment,
                    node - self.ranges[segment].symbols.start,
                    section::SEG_OUT_SYMBOLS,
                    section::SEG_OUT_SYMBOL_OFFSETS,
                )
            } else {
                let file = node - self.symbol_total;
                let segment = self.segment_of(file, false);
                (
                    segment,
                    file - self.ranges[segment].files.start,
                    section::SEG_OUT_FILES,
                    section::SEG_OUT_FILE_OFFSETS,
                )
            };
            let (Some(offsets), Some(records)) = (
                self.seg_cast::<u32>(segment, offsets_kind),
                self.seg_cast::<EdgeRecord>(segment, records_kind),
            ) else {
                return &[];
            };
            return self.verified_segment_slice(
                section::segment_section(segment, records_kind),
                records,
                section::segment_section(segment, offsets_kind),
                offsets,
                local,
            );
        }
        self.adjacent(node, self.forward_records(), self.forward_offsets())
    }

    /// Incoming edges of a node (`node` field = source).
    pub fn incoming(&self, node: u32) -> &[EdgeRecord] {
        if self.is_image() {
            let node = node as usize;
            if node >= self.node_count() {
                return &[];
            }
            let segment = if node < self.symbol_total {
                self.segment_of(node, true)
            } else {
                self.segment_of(node - self.symbol_total, false)
            };
            let range = &self.ranges[segment];
            let local = if node < self.symbol_total {
                node - range.symbols.start
            } else {
                range.symbols.len() + node - self.symbol_total - range.files.start
            };
            let (Some(offsets), Some(records)) = (
                self.seg_cast::<u32>(segment, section::SEG_INCOMING_OFFSETS),
                self.seg_cast::<EdgeRecord>(segment, section::SEG_INCOMING),
            ) else {
                return &[];
            };
            return self.verified_segment_slice(
                section::segment_section(segment, section::SEG_INCOMING),
                records,
                section::segment_section(segment, section::SEG_INCOMING_OFFSETS),
                offsets,
                local,
            );
        }
        self.adjacent(node, self.reverse_records(), self.reverse_offsets())
    }

    fn adjacent<'a>(
        &self,
        node: u32,
        records: &'a [EdgeRecord],
        offsets: &[u32],
    ) -> &'a [EdgeRecord] {
        let (Some(&start), Some(&end)) =
            (offsets.get(node as usize), offsets.get(node as usize + 1))
        else {
            return &[];
        };
        records
            .get(start as usize..end as usize)
            .unwrap_or_default()
    }

    pub fn modules(&self) -> &[ModuleRecord] {
        self.slice(section::MODULES)
    }

    pub fn module_edges(&self) -> &[ModuleEdgeRecord] {
        self.slice(section::MODULE_EDGES)
    }

    pub fn externals(&self) -> &[ExternalRecord] {
        self.slice(section::EXTERNALS)
    }

    pub fn envs(&self) -> &[EnvRecord] {
        self.slice(section::ENVS)
    }

    /// Expand a direct relation in source order without allocating or resolving by name.
    pub fn visit_occurrences(
        &self,
        source: u32,
        target: u32,
        record: &EdgeRecord,
        mut visit: impl FnMut(Edge),
    ) {
        let mut edge = Edge {
            source,
            target,
            kind: record.kind(),
            confidence: if record.is_exact() {
                Confidence::Exact
            } else {
                Confidence::Inferred
            },
            line: record.line,
            byte: u32::from(record.position).wrapping_sub(1),
            owner: 0,
        };
        if record.position != EXTENDED {
            visit(edge);
            return;
        }
        let groups = self.slice::<OccurrenceGroup>(section::OCCURRENCE_GROUPS);
        let Ok(index) =
            groups.binary_search_by_key(&(source, target, record.kind), OccurrenceGroup::key)
        else {
            return;
        };
        let bytes = self.container.section(section::OCCURRENCES);
        let start = groups[index].offset();
        let end = groups
            .get(index + 1)
            .map_or(bytes.len(), OccurrenceGroup::offset);
        let Some(data) = bytes.get(start..end) else {
            return;
        };
        if !self
            .container
            .verify_range(section::OCCURRENCES, start..end)
        {
            return;
        }
        let mut decoder = Decoder::new(data);
        let Ok(count) = decoder.len() else { return };
        edge.line = 0;
        edge.byte = 0;
        for _ in 0..count {
            let (Ok(packed), Ok(delta)) = (decoder.var(), decoder.signed()) else {
                return;
            };
            let Some(line) = u32::try_from(packed >> 2)
                .ok()
                .and_then(|d| edge.line.checked_add(d))
            else {
                return;
            };
            let Some(byte) = i64::from(edge.byte)
                .checked_add(delta)
                .and_then(|pos| u32::try_from(pos).ok())
            else {
                return;
            };
            edge.confidence = if packed & 1 == 0 {
                Confidence::Exact
            } else {
                Confidence::Inferred
            };
            edge.line = line;
            edge.byte = byte;
            edge.owner = if packed & 2 == 0 {
                0
            } else {
                let Ok(owner) = decoder.var_u32() else { return };
                owner
            };
            visit(edge);
        }
    }

    pub fn sites(&self) -> &[SiteRecord] {
        self.slice(section::SITES)
    }

    pub fn fields(&self) -> &[FieldsRecord] {
        self.slice(section::FIELDS)
    }

    /// Names that a file exports for a local declaration: file, exported name, local name.
    pub fn export_aliases(&self) -> &[[u32; 3]] {
        self.slice(section::EXPORT_ALIASES)
    }

    /// Physical interface symbols and their canonical symbols, sorted by physical symbol.
    pub fn interface_groups(&self) -> &[[u32; 2]] {
        self.slice(section::INTERFACE_GROUPS)
    }

    /// A canonical declaration also belongs to its own group.
    pub fn interface_group(&self, node: u32) -> Option<u32> {
        let groups = self.interface_groups();
        groups
            .binary_search_by_key(&node, |pair| pair[0])
            .ok()
            .map(|position| groups[position][1])
    }

    /// Returns the logical identity of a physical interface declaration, or the node itself.
    pub fn interface_canonical(&self, node: u32) -> u32 {
        self.interface_group(node).unwrap_or(node)
    }

    /// Returns all physical declarations in the same proven group, including the given node.
    pub fn interface_parts(&self, node: u32) -> impl Iterator<Item = u32> + '_ {
        let group = self.interface_group(node);
        let groups = if group.is_some() {
            self.interface_groups()
        } else {
            &[]
        };
        let canonical = group.unwrap_or(node);
        groups
            .iter()
            .filter(move |pair| pair[1] == canonical)
            .map(|pair| pair[0])
            .chain(group.is_none().then_some(node))
    }

    fn typescript_namespace_path(&self, symbol: &SymbolRecord) -> Option<Vec<String>> {
        let mut scopes = Vec::new();
        let mut parent = symbol.parent;
        let mut remaining = self.symbol_total;
        while parent != u32::MAX {
            if remaining == 0 {
                return None;
            }
            remaining -= 1;
            let module = self.symbol_at(parent as usize)?;
            if module.kind != SymKind::Mod as u8 {
                return None;
            }
            let name = self.string(module.name);
            if name == "global" || name.starts_with('"') || name.starts_with('\'') {
                return None;
            }
            let parts: Vec<_> = name.split('.').map(|part| part.trim().to_owned()).collect();
            if parts.iter().any(String::is_empty) {
                return None;
            }
            scopes.push(parts);
            parent = module.parent;
        }
        scopes.reverse();
        Some(scopes.into_iter().flatten().collect())
    }

    fn same_typescript_namespace(&self, left: &SymbolRecord, right: &SymbolRecord) -> bool {
        self.typescript_namespace_path(left)
            .zip(self.typescript_namespace_path(right))
            .is_some_and(|(left, right)| left == right)
    }

    fn valid_interface_groups(&self) -> bool {
        let groups = self.interface_groups();
        if groups.windows(2).any(|pair| pair[0][0] >= pair[1][0]) {
            return false;
        }
        groups.iter().all(|&[part, canonical]| {
            let (Some(part_symbol), Some(canonical_symbol)) = (
                self.symbol_at(part as usize),
                self.symbol_at(canonical as usize),
            ) else {
                return false;
            };
            let own = groups
                .binary_search_by_key(&canonical, |pair| pair[0])
                .ok()
                .is_some_and(|position| groups[position][1] == canonical);
            // The declarations of a `partial` class of .NET share namespace, name and kind.
            let dotnet = |symbol: &SymbolRecord| {
                let file = self.files().get(symbol.file as usize)?;
                let family = file.file_type()?.family();
                (family == FileType::CSharp).then_some(file.module)
            };
            if let (Some(part_module), Some(module)) =
                (dotnet(part_symbol), dotnet(canonical_symbol))
            {
                return own
                    && part_module == module
                    && part_symbol.name == canonical_symbol.name
                    && part_symbol.kind == canonical_symbol.kind
                    && part_symbol.kind().is_type();
            }
            // `@interface`, categories and `@implementation` of an Objective-C class.
            let objc = |symbol: &SymbolRecord| {
                let file = self.files().get(symbol.file as usize);
                file.and_then(FileRecord::file_type) == Some(FileType::ObjC)
                    && symbol.kind == SymKind::Class as u8
            };
            if objc(part_symbol) && objc(canonical_symbol) {
                return own && part_symbol.name == canonical_symbol.name;
            }
            let same_file = part_symbol.file == canonical_symbol.file;
            let valid_origin = if same_file {
                canonical <= part
                    && part_symbol.flags & FLAG_TYPESCRIPT_AUGMENTATION == 0
                    && canonical_symbol.flags & FLAG_TYPESCRIPT_AUGMENTATION == 0
                    && part_symbol.exported == canonical_symbol.exported
                    && self.same_typescript_namespace(part_symbol, canonical_symbol)
            } else {
                let typescript_files = self
                    .files()
                    .get(part_symbol.file as usize)
                    .is_some_and(|file| file.file_type == FileType::TypeScript as u8)
                    && self
                        .files()
                        .get(canonical_symbol.file as usize)
                        .is_some_and(|file| file.file_type == FileType::TypeScript as u8);
                typescript_files
                    && ((part_symbol.flags & FLAG_TYPESCRIPT_AUGMENTATION != 0
                        && canonical_symbol.flags & FLAG_TYPESCRIPT_AUGMENTATION == 0
                        && canonical_symbol.exported == 1
                        && part_symbol.parent == u32::MAX
                        && canonical_symbol.parent == u32::MAX)
                        || (part_symbol.flags & FLAG_TYPESCRIPT_GLOBAL_INTERFACE != 0
                            && canonical_symbol.flags & FLAG_TYPESCRIPT_GLOBAL_INTERFACE != 0
                            && self
                                .same_typescript_global_namespace(part_symbol, canonical_symbol)))
            };
            valid_origin
                && part_symbol.kind == SymKind::Iface as u8
                && canonical_symbol.kind == SymKind::Iface as u8
                && part_symbol.name == canonical_symbol.name
                && own
        })
    }

    fn same_typescript_global_namespace(&self, left: &SymbolRecord, right: &SymbolRecord) -> bool {
        self.typescript_global_namespace_path(left)
            .zip(self.typescript_global_namespace_path(right))
            .is_some_and(|(left, right)| left == right)
    }

    fn typescript_global_namespace_path(&self, symbol: &SymbolRecord) -> Option<Vec<String>> {
        let mut scopes = Vec::new();
        let mut parent = symbol.parent;
        let mut remaining = self.symbol_total;
        while parent != u32::MAX {
            if remaining == 0 {
                return None;
            }
            remaining -= 1;
            let module = self.symbol_at(parent as usize)?;
            if module.kind != SymKind::Mod as u8 {
                return None;
            }
            let name = self.string(module.name);
            if name.starts_with('"') || name.starts_with('\'') {
                return None;
            }
            let parts: Vec<_> = name.split('.').map(|part| part.trim().to_owned()).collect();
            if parts.iter().any(String::is_empty) {
                return None;
            }
            scopes.push(parts);
            parent = module.parent;
        }
        scopes.reverse();
        Some(scopes.into_iter().flatten().collect())
    }

    pub fn tokens(&self) -> &[TokenRecord] {
        self.slice(section::TOKENS)
    }

    /// Postings of a token, by binary search over the sorted token table.
    pub fn postings(&self, token: &str) -> Vec<PostingRecord> {
        let tokens = self.tokens();
        let Ok(found) = tokens.binary_search_by(|record| self.string(record.token).cmp(token))
        else {
            return Vec::new();
        };
        let record = tokens[found];
        // Verify the blocks the decoded range can overlap before the bytes are scored.
        let section_len = self.container.section(section::POSTINGS).len();
        let end = (record.start as usize)
            .saturating_add(record.count as usize * posting_code::LONGEST)
            .min(section_len);
        if !self
            .container
            .verify_range(section::POSTINGS, record.start as usize..end)
        {
            return Vec::new();
        }
        let bytes = self
            .container
            .section(section::POSTINGS)
            .get(record.start as usize..)
            .unwrap_or_default();
        let mut decoder = Decoder::new(bytes);
        let mut list = Vec::with_capacity(record.count as usize);
        let mut node = 0u32;
        for _ in 0..record.count {
            let Ok((delta, packed)) = posting_code::decode(&mut decoder) else {
                break;
            };
            node = node.wrapping_add(delta);
            list.push(PostingRecord { node, packed });
        }
        list
    }

    /// Members (methods, associated items) of a type symbol.
    pub fn members(&self, owner: u32) -> impl Iterator<Item = u32> + '_ {
        let pairs = self.slice::<[u32; 2]>(section::MEMBERS);
        let start = pairs.partition_point(|pair| pair[0] < owner);
        pairs[start..]
            .iter()
            .take_while(move |pair| pair[0] == owner)
            .map(|pair| pair[1])
    }

    /// Stale doc references: (referring node, line, text string id).
    pub fn stale(&self) -> &[[u32; 3]] {
        self.slice(section::STALE)
    }

    /// Whether some reference to `name` stayed ambiguous.
    pub fn is_ambiguous_name(&self, name: &str) -> bool {
        self.slice::<u32>(section::AMBIGUOUS)
            .iter()
            .any(|&id| self.string(id) == name)
    }

    /// Interned names of ambiguous references; equal names have equal ids.
    pub fn ambiguous_names(&self) -> &[u32] {
        self.slice(section::AMBIGUOUS)
    }

    pub fn lengths(&self) -> &[LengthRecord] {
        self.slice(section::LENGTHS)
    }

    pub fn averages(&self) -> [f32; FIELDS] {
        let mut averages = [1.0; FIELDS];
        for (slot, value) in averages
            .iter_mut()
            .zip(self.slice::<f32>(section::AVERAGES))
        {
            *slot = *value;
        }
        averages
    }
}

/// Records of one node from a segment's rebased offsets.
fn segment_slice<'a>(records: &'a [EdgeRecord], offsets: &[u32], local: usize) -> &'a [EdgeRecord] {
    let (Some(&start), Some(&end)) = (offsets.get(local), offsets.get(local + 1)) else {
        return &[];
    };
    records
        .get(start as usize..end as usize)
        .unwrap_or_default()
}

impl SymbolRecord {
    pub fn kind(&self) -> SymKind {
        SymKind::from_u8(self.kind).unwrap_or(SymKind::Fn)
    }
}

impl FileRecord {
    pub fn role(&self) -> Role {
        Role::from_u8(self.role).unwrap_or(Role::Other)
    }

    pub fn file_type(&self) -> Option<FileType> {
        FileType::from_u8(self.file_type)
    }

    pub fn coverage(&self) -> Coverage {
        Coverage::from_u8(self.coverage).unwrap_or(Coverage::Failed)
    }
}

impl EdgeRecord {
    pub fn kind(&self) -> EdgeKind {
        EdgeKind::from_u8(self.kind).unwrap_or(EdgeKind::Uses)
    }

    pub fn is_exact(&self) -> bool {
        self.confidence == Confidence::Exact as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::graph::{
        Edge, GraphFile, GraphSymbol, STABLE_PATH_BITS, STABLE_SYMBOL_BITS, stable_segment,
    };
    use std::error::Error;
    use std::fs;

    fn file(path: &str, first_symbol: u32, symbol_count: u32) -> GraphFile {
        GraphFile {
            path: path.to_owned(),
            kib: 1,
            role: Role::Src,
            file_type: None,
            module: 0,
            lines: 20,
            first_symbol,
            symbol_count,
            ambiguous: 0,
            entry: false,
            coverage: Coverage::Complete,
            doc: String::new(),
            keys: String::new(),
            terms: String::new(),
        }
    }

    fn symbol(file: u32, parent: u32, name: &str, qualified: &str, line: u32) -> GraphSymbol {
        GraphSymbol {
            file,
            kind: SymKind::Fn,
            name: Name::new(name),
            qualified: Name::new(qualified),
            parent,
            line,
            end_line: line + 2,
            signature: Name::new(qualified),
            doc: String::new(),
            terms: String::new(),
            exported: true,
            flags: 0,
            rank: 0.0,
        }
    }

    fn edge(source: u32, target: u32, kind: EdgeKind, line: u32) -> Edge {
        Edge {
            source,
            target,
            kind,
            confidence: Confidence::Exact,
            line,
            byte: crate::domain::facts::NO_BYTE,
            owner: 0,
        }
    }

    #[test]
    fn image_roundtrip_preserves_edges_ranges_and_members() -> Result<(), Box<dyn Error>> {
        let graph = Graph {
            files: vec![
                file("src/zeta.rs", 0, 2),
                file("src/alpha.rs", 2, 2),
                file("src/mid.rs", 4, 0),
            ],
            sites: Vec::new(),
            symbols: vec![
                symbol(0, u32::MAX, "alpha", "zeta.alpha", 10),
                symbol(0, u32::MAX, "beta", "zeta.beta", 20),
                symbol(1, u32::MAX, "gamma", "alpha.gamma", 5),
                symbol(1, 2, "delta", "alpha.gamma.delta", 8),
            ],
            occurrences: vec![
                edge(0, 2, EdgeKind::Calls, 10),
                Edge {
                    byte: 70000,
                    confidence: Confidence::Inferred,
                    ..edge(0, 2, EdgeKind::Calls, 11)
                },
            ],
            // Old numbering: symbols 0..4, files 4 (zeta), 5 (alpha), 6 (mid).
            edges: vec![
                edge(0, 2, EdgeKind::Calls, 10),
                edge(2, 0, EdgeKind::Uses, 3),
                edge(3, 1, EdgeKind::Calls, 7),
                edge(0, 5, EdgeKind::Uses, 1),
                edge(4, 3, EdgeKind::Calls, 2),
                edge(4, 6, EdgeKind::Uses, 5),
                // Second edge into beta: its segment's symbol-incoming total (3)
                // differs from its symbol count (2).
                edge(0, 1, EdgeKind::Uses, 4),
            ],
            modules: Vec::new(),
            module_edges: Vec::new(),
            externals: Vec::new(),
            envs: Vec::new(),
            fields: Vec::new(),
            export_aliases: Vec::new(),
            interface_groups: Vec::new(),
            members: vec![(2, 3)],
            stale: Vec::new(),
            ambiguous_names: Vec::new(),
            ambiguous_by_file: Vec::new(),
        };
        let root = crate::infra::testdir::TestDir::new("derived-image-roundtrip")?;
        let path = root.path().join("derived");
        let bytes = build_image(graph, &[], &[], &[], None, |sections| {
            crate::infra::store::container::build(Kind::Image, sections)
        });
        fs::write(&path, &bytes)?;
        let container = Container::open(&path, Kind::Image).map_err(|error| error.to_string())?;
        let derived = Derived::open(container).ok_or("image opens")?;
        let files = derived.files();
        assert_eq!(files.len(), 3);
        let segment_of = |path: &str| {
            stable_segment(
                (xxhash_rust::xxh3::xxh3_64(path.as_bytes()) & ((1u64 << STABLE_PATH_BITS) - 1))
                    << STABLE_SYMBOL_BITS,
            )
        };
        let segments: Vec<usize> = files
            .iter()
            .map(|record| segment_of(derived.string(record.path)))
            .collect();
        assert!(
            segments.windows(2).all(|pair| pair[0] <= pair[1]),
            "files not segment-major: {segments:?}"
        );
        let symbols: Vec<&SymbolRecord> = derived.symbols_iter().collect();
        assert_eq!(symbols.len(), 4);
        for (index, symbol) in symbols.iter().enumerate() {
            let owner = &files[symbol.file as usize];
            let index = index as u32;
            assert!(
                owner.first_symbol <= index && index < owner.first_symbol + owner.symbol_count,
                "symbol {index} outside its file range"
            );
        }
        let node_of = |name: &str| -> Result<u32, Box<dyn Error>> {
            symbols
                .iter()
                .position(|symbol| derived.string(symbol.name) == name)
                .ok_or_else(|| "symbol exists".into())
                .map(|position| position as u32)
        };
        let file_node = |path: &str| -> Result<u32, Box<dyn Error>> {
            files
                .iter()
                .position(|record| derived.string(record.path) == path)
                .ok_or_else(|| "file exists".into())
                .map(|index| symbols.len() as u32 + index as u32)
        };
        let alpha = node_of("alpha")?;
        let beta = node_of("beta")?;
        let gamma = node_of("gamma")?;
        let delta = node_of("delta")?;
        let zeta_file = file_node("src/zeta.rs")?;
        let alpha_file = file_node("src/alpha.rs")?;
        let mid_file = file_node("src/mid.rs")?;
        assert_eq!(symbols[delta as usize].parent, gamma);
        let members: Vec<u32> = derived.members(gamma).collect();
        assert_eq!(members, [delta]);
        let mut sites = Vec::new();
        for record in derived
            .incoming(gamma)
            .iter()
            .filter(|record| record.node == alpha)
        {
            derived.visit_occurrences(alpha, gamma, record, |edge| sites.push(edge));
        }
        assert_eq!(
            sites,
            [
                edge(alpha, gamma, EdgeKind::Calls, 10),
                Edge {
                    byte: 70000,
                    confidence: Confidence::Inferred,
                    ..edge(alpha, gamma, EdgeKind::Calls, 11)
                },
            ]
        );
        let expected: [(u32, u32, EdgeKind, u32); 7] = [
            (alpha, gamma, EdgeKind::Calls, 10),
            (gamma, alpha, EdgeKind::Uses, 3),
            (delta, beta, EdgeKind::Calls, 7),
            (alpha, alpha_file, EdgeKind::Uses, 1),
            (zeta_file, delta, EdgeKind::Calls, 2),
            (zeta_file, mid_file, EdgeKind::Uses, 5),
            (alpha, beta, EdgeKind::Uses, 4),
        ];
        for &(source, target, kind, line) in &expected {
            assert!(
                derived
                    .outgoing(source)
                    .iter()
                    .any(|record| record.node == target
                        && record.kind == kind as u8
                        && record.line == line),
                "missing outgoing {source}->{target}"
            );
            assert!(
                derived
                    .incoming(target)
                    .iter()
                    .any(|record| record.node == source
                        && record.kind == kind as u8
                        && record.line == line),
                "missing incoming {source}->{target}"
            );
        }
        let total_out: usize = (0..derived.node_count() as u32)
            .map(|node| derived.outgoing(node).len())
            .sum();
        let total_in: usize = (0..derived.node_count() as u32)
            .map(|node| derived.incoming(node).len())
            .sum();
        assert_eq!(total_out, expected.len());
        assert_eq!(total_in, expected.len());
        for (index, symbol) in symbols.iter().enumerate() {
            let direct = derived.symbol_at(index).ok_or("direct symbol missing")?;
            assert_eq!(direct.name, symbol.name, "symbol_at mismatch at {index}");
        }
        assert!(derived.symbol_at(symbols.len()).is_none());
        assert!(
            derived
                .postings("alpha")
                .iter()
                .any(|posting| posting.node == alpha),
            "search posting for alpha missing"
        );
        Ok(())
    }
}
