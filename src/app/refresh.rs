//! Index refresh: lock, scan, extract changed files, rewrite changed shards, file table and meta
//! (`docs/documentation.md`, Architecture).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use super::error::AppError;
use super::workspace::Workspace;
use crate::domain::corpus::{ChangeSet, DirFingerprint, FileRecord, RuleInput};
use crate::domain::facts::{Coverage, Facts};
use crate::domain::graph::{
    Edge, STABLE_PATH_BITS, STABLE_SEGMENTS, STABLE_SYMBOL_BITS, SiteKind, stable_segment,
};
use crate::domain::name::Name;
use crate::domain::role::Role;
use crate::extract;
use crate::infra::alloc_stats::{self, stage};
use crate::infra::lock::{self, WriterLock};
use crate::infra::scan;
use crate::infra::store::container::{Kind, OpenError};
use crate::infra::store::derived;
use crate::infra::store::{self, Meta, SHARDS};
use crate::resolve;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Refresh under the writer lock when anything changed.
    Write,
    /// Never write; fail with exit 5 when the index is missing or stale.
    ReadOnly,
}

/// What a refresh did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub files: usize,
    pub changed: usize,
    pub deleted: usize,
    pub bytes_written: u64,
    pub rebuilt: bool,
}

pub fn refresh(workspace: &Workspace, mode: Mode) -> Result<Report, AppError> {
    let store = &workspace.store;
    if mode == Mode::ReadOnly {
        let (stored, meta) = stored_state(workspace).ok_or(AppError::Stale("index missing"))?;
        if meta.binary_version != derive_version() {
            return Err(AppError::Stale("index stale"));
        }
        let derived_for_scan = load_fingerprints(workspace);
        let previous = derived_for_scan
            .as_ref()
            .map(|derived| scan::StoredFingerprints { derived });
        let changes = scan::scan_fingerprints(
            &workspace.root,
            &workspace.excluded(),
            &stored,
            meta.write_time_ns,
            None,
            previous,
        )
        .map_err(AppError::io("scan source"))?;
        if changes.has_content_changes() {
            return Err(AppError::Stale("index stale"));
        }
        return Ok(Report {
            files: if changes.fingerprint_quiet {
                stored.len()
            } else {
                changes.records.len()
            },
            ..Report::default()
        });
    }
    store.create_dirs().map_err(AppError::index_io(format!(
        "create index {}",
        store.dir.display()
    )))?;
    let _lock =
        WriterLock::acquire(&store.dir, lock::WAIT).map_err(AppError::index_io("lock index"))?;
    let previous = stored_state(workspace);
    let rebuilt = previous.is_none();
    let (stored, write_time_ns) = previous.map_or((Vec::new(), 0), |(stored, meta)| {
        (stored, meta.write_time_ns)
    });
    let scan_start = now_ns();
    let derived_valid = derived_is_valid(workspace);
    let derived_for_scan = if !rebuilt && derived_valid {
        load_fingerprints(workspace)
    } else {
        None
    };
    let previous_fingerprints = derived_for_scan
        .as_ref()
        .map(|derived| scan::StoredFingerprints { derived });
    alloc_stats::start();
    let mut changes = scan::scan_fingerprints(
        &workspace.root,
        &workspace.excluded(),
        &stored,
        write_time_ns,
        Some(&extract_source),
        previous_fingerprints,
    )
    .map_err(AppError::io("scan source"))?;
    let mut report = Report {
        files: if changes.fingerprint_quiet {
            stored.len()
        } else {
            changes.records.len()
        },
        changed: changes.changed.len(),
        deleted: changes.deleted.len(),
        rebuilt,
        bytes_written: 0,
    };
    if changes.is_empty() && !rebuilt && derived_valid {
        // The process ends soon: freeing thousands of records would only delay the answer.
        std::mem::forget(changes);
        std::mem::forget(stored);
        return Ok(report);
    }
    let meta = Meta {
        extraction_version: extract::extraction_version(),
        binary_version: derive_version(),
        root: workspace.root.to_string_lossy().into_owned(),
        write_time_ns: scan_start,
    };
    stage("scan");
    store.remove_temp_leftovers();
    if changes.has_content_changes() || rebuilt || !derived_valid {
        report.bytes_written += invalidate_meta(workspace, &meta)?;
    }
    let extracted = std::mem::take(&mut changes.facts);
    let changed_hashes: Vec<(usize, u64)> = changes
        .changed
        .iter()
        .copied()
        .zip(&extracted)
        .map(|(index, facts)| {
            (
                index,
                facts.as_ref().map_or_else(
                    || resolve::surface_hash(&Facts::default()),
                    |facts| resolve::surface_hash(facts),
                ),
            )
        })
        .collect();
    // A manifest-bearing file can lose its manifest facts by becoming unparseable
    // (an invalid deno.json parses to nothing), so the gate keys on the file kind
    // that can carry manifest facts, exactly as extraction does — never on the
    // parsed result alone.
    let manifest_changed = changes
        .changed
        .iter()
        .copied()
        .zip(&extracted)
        .any(|(index, facts)| {
            let record = &changes.records[index];
            let name = crate::domain::role::file_name(&record.path);
            record.role == Role::Manifest
                || (record.role == Role::Config
                    && (extract::manifest::is_project_config(name)
                        || extract::manifest::is_deno_config(name)))
                || facts.as_ref().is_some_and(|facts| facts.manifest.is_some())
        });
    let changed_facts: Vec<(usize, Option<&Facts>)> = changes
        .changed
        .iter()
        .copied()
        .zip(&extracted)
        .map(|(index, facts)| (index, facts.as_deref()))
        .collect();
    let tier1 = if (changes.has_content_changes() || rebuilt || !derived_valid) && !rebuilt {
        tier1_plan(
            workspace,
            &changes.records,
            &changed_hashes,
            &changed_facts,
            manifest_changed,
            changes.deleted.is_empty(),
        )
    } else {
        None
    };
    let (written, known) = write_shards(workspace, &changes, extracted, rebuilt)?;
    report.bytes_written += written;
    stage("shards");
    if changes.has_content_changes() || rebuilt || !derived_valid {
        report.bytes_written += write_derived(
            workspace,
            &changes.records,
            known,
            tier1.as_ref(),
            &changes.dir_fingerprints,
            &changes.rule_inputs,
        )?;
    }
    stage("write-derived");
    report.bytes_written += store
        .write_files(&changes.records)
        .map_err(AppError::index_io("write file table"))?;
    report.bytes_written += store
        .write_meta(&meta)
        .map_err(AppError::index_io("write meta"))?;
    alloc_stats::written(report.bytes_written);
    Ok(report)
}

/// Binary version plus resolver version: derived data is only valid for the build that wrote it.
fn derive_version() -> String {
    format!(
        "{}+r{}",
        env!("CARGO_PKG_VERSION"),
        resolve::RESOLVE_VERSION
    )
}

/// Cheap validity for the refresh decision: written by this build and present with a valid
/// header. The full checksum is verified when a query opens the file; a corrupt file is then
/// re-derived by [`rederive`].
fn derived_is_valid(workspace: &Workspace) -> bool {
    workspace
        .store
        .read_meta()
        .is_ok_and(|meta| meta.binary_version == derive_version())
        && workspace.store.has_valid_header("derived", Kind::Image)
}

/// The previous image for the quiet fingerprint check (TASK 232), when it opens
/// cleanly; any failure leaves the entry-level walk in charge.
fn load_fingerprints(workspace: &Workspace) -> Option<derived::Derived> {
    let container = workspace
        .store
        .read_container("derived", Kind::Image)
        .ok()?;
    derived::Derived::open(container)
}

/// Rebuilds `derived` from the stored facts, under the writer lock.
pub fn rederive(workspace: &Workspace) -> Result<(), AppError> {
    let _lock = WriterLock::acquire(&workspace.store.dir, lock::WAIT)
        .map_err(AppError::index_io("lock index"))?;
    let (records, meta) = stored_state(workspace)
        .ok_or_else(|| AppError::Invalid("index changed during recovery; retry".to_owned()))?;
    invalidate_meta(workspace, &meta)?;
    // Capture the quiet-check side data at the stored write time so the
    // rebuilt image matches a fresh build; writing empty fingerprints
    // would leave the quiet check disabled until the next content change
    // (the refresh after a repair would early-return on the valid image).
    // When the tree moved since the stored state, the capture does not
    // describe `records`, so the side data stays empty and the next
    // refresh recaptures it with the rewrite its scan already triggers.
    let (mut dirs, mut inputs) = (Vec::new(), Vec::new());
    if let Ok(changes) = scan::scan_fingerprints(
        &workspace.root,
        &workspace.excluded(),
        &records,
        meta.write_time_ns,
        None,
        None,
    ) && changes.records == records
    {
        dirs = changes.dir_fingerprints;
        inputs = changes.rule_inputs;
    }
    write_derived(workspace, &records, no_known_facts(), None, &dirs, &inputs)?;
    workspace
        .store
        .write_meta(&meta)
        .map_err(AppError::index_io("finish index recovery"))?;
    Ok(())
}

/// Invalidate the current generation before changing any of its shards.
fn invalidate_meta(workspace: &Workspace, meta: &Meta) -> Result<u64, AppError> {
    let mut pending = meta.clone();
    pending.extraction_version ^= 1;
    pending.binary_version.clear();
    workspace
        .store
        .write_meta(&pending)
        .map_err(AppError::index_io("begin index update"))
}

/// Facts per shard in the order of its files; `None` where the stored shard must be read.
type KnownFacts = Vec<Option<Vec<Facts>>>;
type ShardMember<'a> = (&'a FileRecord, Option<Box<Facts>>);

fn no_known_facts() -> KnownFacts {
    (0..SHARDS).map(|_| None).collect()
}

/// Resolves the facts of every file and writes the `derived` file. With a tier-1
/// plan only the dirty files are resolved; clean outcomes are reconstructed from
/// the previous image (see [`tier1_plan`]).
fn write_derived(
    workspace: &Workspace,
    records: &[FileRecord],
    known: KnownFacts,
    tier1: Option<&Tier1>,
    dir_fingerprints: &[DirFingerprint],
    rule_inputs: &[RuleInput],
) -> Result<u64, AppError> {
    let mut needed: Vec<Vec<&FileRecord>> = (0..SHARDS).map(|_| Vec::new()).collect();
    for record in records.iter().filter(|record| record.role.is_extracted()) {
        needed[store::shard_of(&record.path)].push(record);
    }
    let shards = needed
        .into_par_iter()
        .zip(known)
        .enumerate()
        .map(|(shard, (files, known))| -> Result<_, AppError> {
            if let Some(facts) = known {
                return Ok((facts, 0));
            }
            if files.is_empty() {
                return Ok((Vec::new(), 0));
            }
            if let Ok(entries) = workspace.store.read_shard(shard)
                && entries.len() == files.len()
                && entries
                    .iter()
                    .zip(&files)
                    .all(|((path, content_hash, _), file)| {
                        path == &file.path && *content_hash == file.hash
                    })
            {
                return Ok((entries.into_iter().map(|(_, _, facts)| facts).collect(), 0));
            }
            let facts: Vec<Facts> = files
                .par_iter()
                .map(|record| extract_file(workspace, record))
                .collect::<Result<_, _>>()?;
            let entries: Vec<(&str, u128, &Facts)> = files
                .iter()
                .zip(&facts)
                .map(|(record, facts)| (record.path.as_str(), record.hash, facts))
                .collect();
            let written = workspace
                .store
                .write_shard(shard, &entries)
                .map_err(AppError::index_io(format!("recover fact shard {shard:02}")))?;
            Ok((facts, written))
        })
        .collect::<Vec<_>>();
    let mut recovered_bytes = 0;
    let mut per_shard = Vec::with_capacity(SHARDS);
    for shard in shards {
        let (entries, written) = shard?;
        recovered_bytes += written;
        per_shard.push(Vec::into_iter(entries));
    }
    // Every shard lists its extracted files in the order of `records`.
    let facts: Vec<Option<Box<Facts>>> = records
        .iter()
        .map(|record| {
            if !record.role.is_extracted() {
                return Ok(None);
            }
            let entry = per_shard[store::shard_of(&record.path)].next();
            entry.map(|facts| Some(Box::new(facts))).ok_or_else(|| {
                AppError::Invalid(format!(
                    "fact missing for {}; cannot rebuild derived index",
                    record.path
                ))
            })
        })
        .collect::<Result<_, _>>()?;
    drop(per_shard);
    stage("facts");
    let all_hashes: Vec<u64> = match tier1 {
        Some(plan) => plan.hashes.clone(),
        None => facts
            .iter()
            .map(|facts| {
                facts.as_ref().map_or_else(
                    || resolve::surface_hash(&Facts::default()),
                    |facts| resolve::surface_hash(facts),
                )
            })
            .collect(),
    };
    let counts: Vec<usize> = facts
        .iter()
        .map(|facts| facts.as_ref().map_or(0, |facts| facts.symbols.len()))
        .collect();
    let mentions = name_mentions(&facts);
    let graph = match tier1 {
        Some(plan) if module_names_match(plan, records, &facts) => {
            match OldImage::new(&plan.derived, records, &counts) {
                Some(old) => {
                    resolve::build_with_clean(records, facts, &plan.dirty, &old, plan.expand)
                }
                None => resolve::build(records, facts),
            }
        }
        _ => resolve::build(records, facts),
    };
    stage("resolve");
    let written = derived::build_image(
        graph,
        &all_hashes,
        &mentions,
        dir_fingerprints,
        rule_inputs,
        |sections| {
            stage("derive");
            workspace.store.write_derived(sections)
        },
    );
    written
        .map(|bytes| bytes + recovered_bytes)
        .map_err(AppError::index_io("write derived data"))
}

/// A delta plan (TASK 217): the previous image plus the seed dirty set and the
/// per-file surface hashes in records order. Tier 1 (`expand` false) applies when
/// every changed file's surface is unchanged; tier 2 seeds additionally with the
/// files mentioning changed names. Clean outcomes are reconstructed from the
/// image and are exact because files outside the (expanded) dirty set have no
/// resolution input that changed.
///
/// Tier 3 (no plan, whole-root resolve on the same mapped data) fires when any of
/// these holds: a rebuild is pending; files were added or deleted; a changed file
/// can carry manifest facts (by file kind, parseable or not); a file's role or
/// file type changed; a tier-2 dirty file carries re-exports; the fresh module
/// assignment differs from the image; or any image section the plan reads fails
/// verification. There is no dirty-share threshold: at a full seed the tier-2
/// path resolves everything the full path resolves and skips only the clean
/// reconstruction, so a threshold would save nothing measurable.
struct Tier1 {
    derived: derived::Derived,
    dirty: BTreeSet<u32>,
    hashes: Vec<u64>,
    expand: bool,
    old_module_names: Vec<String>,
}

fn name_hash58(name: &str) -> u64 {
    xxhash_rust::xxh3::xxh3_64(name.as_bytes()) & ((1u64 << 58) - 1)
}

/// Sorted, deduplicated (name hash58, records file) mention pairs from every
/// file's references — the tier-2 closure index persisted in the image.
fn name_mentions(facts: &[Option<Box<Facts>>]) -> Vec<(u64, u32)> {
    let mut pairs: Vec<(u64, u32)> = Vec::new();
    for (file, facts) in facts.iter().enumerate() {
        let Some(facts) = facts else { continue };
        let mut names: Vec<&str> = Vec::with_capacity(facts.refs.len() * 2);
        for reference in &facts.refs {
            names.push(reference.name.as_str());
            if let Some(qualifier) = reference.qualifier {
                if let Some(payload) = qualifier
                    .as_str()
                    .strip_prefix(crate::domain::facts::LUA_LOCAL_PREFIX)
                {
                    // A local alias can hide the changed symbol's actual name.
                    for alias in payload.split(crate::domain::facts::LUA_LOCAL_SEPARATOR) {
                        if !alias.is_empty() && !alias.starts_with('#') {
                            let name = alias.rsplit(['/', '.']).next().unwrap_or_default();
                            if !name.is_empty() {
                                names.push(name);
                            }
                        }
                    }
                } else {
                    names.push(qualifier.as_str());
                }
            }
        }
        names.sort_unstable();
        names.dedup();
        pairs.extend(
            names
                .into_iter()
                .map(|name| (name_hash58(name), file as u32)),
        );
    }
    pairs.sort_unstable();
    pairs.dedup();
    pairs
}

/// Names whose resolution inputs changed in the dirty files: added/removed symbol
/// names, names in changed signatures and owners, and every new import name.
/// Over-approximation is safe: extra names only widen the closure.
fn changed_names(
    derived: &derived::Derived,
    files: &[derived::FileRecord],
    by_path: &HashMap<&str, usize>,
    records: &[FileRecord],
    changed: &[(usize, Option<&Facts>)],
) -> HashSet<String> {
    let mut names: HashSet<String> = HashSet::new();
    let tokens = |text: &str, names: &mut HashSet<String>| {
        for token in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if !token.is_empty() {
                names.insert(token.to_owned());
            }
        }
    };
    for &(index, facts) in changed {
        let Some(facts) = facts else { continue };
        let permuted = by_path[records[index].path.as_str()];
        let old_file = &files[permuted];
        let mut old: HashMap<String, String> = HashMap::new();
        for symbol in derived
            .symbols_iter()
            .skip(old_file.first_symbol as usize)
            .take(old_file.symbol_count as usize)
        {
            old.insert(
                derived.string(symbol.name).to_owned(),
                derived.string(symbol.signature).to_owned(),
            );
            tokens(derived.string(symbol.prefix), &mut names);
        }
        let mut new: HashMap<String, String> = HashMap::new();
        for symbol in &facts.symbols {
            new.insert(
                symbol.name.as_str().to_owned(),
                symbol.signature.as_str().to_owned(),
            );
            names.insert(symbol.owner.as_str().to_owned());
        }
        for name in old.keys() {
            if !new.contains_key(name) {
                names.insert(name.clone());
            }
        }
        for name in new.keys() {
            if !old.contains_key(name) {
                names.insert(name.clone());
            }
        }
        for (name, old_signature) in &old {
            if let Some(new_signature) = new.get(name)
                && new_signature != old_signature
            {
                names.insert(name.clone());
                tokens(old_signature, &mut names);
                tokens(new_signature, &mut names);
            }
        }
        for import in &facts.imports {
            names.insert(import.spec.as_str().to_owned());
            if let Some(alias) = import.alias {
                names.insert(alias.as_str().to_owned());
            }
            for name in &import.names {
                names.insert(name.as_str().to_owned());
            }
        }
    }
    names
}

#[allow(clippy::too_many_lines)]
fn tier1_plan(
    workspace: &Workspace,
    records: &[FileRecord],
    changed_hashes: &[(usize, u64)],
    changed_facts: &[(usize, Option<&Facts>)],
    manifest_changed: bool,
    no_deletions: bool,
) -> Option<Tier1> {
    if manifest_changed || !no_deletions || changed_hashes.is_empty() {
        return None;
    }
    let container = workspace
        .store
        .read_container("derived", Kind::Image)
        .ok()?;
    let derived = derived::Derived::open(container)?;
    let hashes = derived.surface_hashes();
    let files = derived.files();
    if hashes.len() != records.len() || files.len() != records.len() {
        return None;
    }
    let mut by_path: HashMap<&str, usize> = HashMap::with_capacity(records.len());
    for (permuted, file) in files.iter().enumerate() {
        by_path.insert(derived.string(file.path), permuted);
    }
    if by_path.len() != records.len() {
        return None;
    }
    let mut hashes_records_order = vec![0u64; records.len()];
    for (index, record) in records.iter().enumerate() {
        let &permuted = by_path.get(record.path.as_str())?;
        let old = &files[permuted];
        if old.role != record.role as u8
            || old.file_type != record.file_type.map_or(0, |file_type| file_type as u8)
        {
            return None;
        }
        hashes_records_order[index] = hashes[permuted];
    }
    let segments: Vec<usize> = (0..STABLE_SEGMENTS).collect();
    if !derived.verify_reconstruction_sections(&segments) {
        return None;
    }
    let old_module_names: Vec<String> = records
        .iter()
        .map(|record| {
            derived
                .string(
                    derived.modules()[files[by_path[record.path.as_str()]].module as usize].name,
                )
                .to_owned()
        })
        .collect();
    let unchanged = changed_hashes
        .iter()
        .all(|&(index, hash)| hashes_records_order[index] == hash);
    let (dirty, expand) = if unchanged {
        (
            changed_hashes
                .iter()
                .map(|&(index, _)| index as u32)
                .collect(),
            false,
        )
    } else {
        // Tier 2. Old re-export imports are not in the image, so a dirty file
        // carrying re-exports cannot be diffed safely; fall back to the full path.
        if changed_facts.iter().any(|&(_, facts)| {
            facts.is_some_and(|facts| facts.imports.iter().any(|import| import.reexport))
        }) {
            return None;
        }
        let names = changed_names(&derived, files, &by_path, records, changed_facts);
        let mention_hashes = derived.name_hashes();
        let mention_files = derived.name_files();
        if mention_hashes.len() != mention_files.len() {
            return None;
        }
        let mut seed: BTreeSet<u32> = changed_hashes
            .iter()
            .map(|&(index, _)| index as u32)
            .collect();
        for name in &names {
            let hash = name_hash58(name);
            let lo = mention_hashes.partition_point(|&candidate| candidate < hash);
            let hi = mention_hashes.partition_point(|&candidate| candidate <= hash);
            seed.extend(mention_files[lo..hi].iter().copied());
        }
        (seed, true)
    };
    for &(index, hash) in changed_hashes {
        hashes_records_order[index] = hash;
    }
    Some(Tier1 {
        derived,
        dirty,
        hashes: hashes_records_order,
        expand,
        old_module_names,
    })
}

/// Tier-2 guard: the fresh module assignment must give every file the module name
/// the previous image recorded; a moved assignment (package edit) goes full path.
fn module_names_match(plan: &Tier1, records: &[FileRecord], facts: &[Option<Box<Facts>>]) -> bool {
    if !plan.expand {
        return true;
    }
    let assigned = crate::resolve::modules::assign(records, facts);
    records.iter().enumerate().all(|(index, _)| {
        assigned.modules[assigned.file_module[index] as usize].name == plan.old_module_names[index]
    })
}

/// Clean files' outcomes reconstructed from the previous image (permuted numbering)
/// into graph numbering. Returns `None` when the image's per-file symbol counts do
/// not match the current facts, which sends the refresh down the full path.
struct OldImage<'a> {
    derived: &'a derived::Derived,
    base: Vec<u32>,
    base_old: Vec<u32>,
    counts: Vec<usize>,
    symbol_forward: Vec<u32>,
    symbol_inverse: Vec<u32>,
    file_forward: Vec<u32>,
    file_inverse: Vec<u32>,
    symbol_count: usize,
    old_symbol_count: usize,
    evidence: Vec<Vec<(u32, u32, Name, SiteKind)>>,
    stale: Vec<Vec<(u32, u32, Name)>>,
    ambiguous_names: Vec<Vec<Name>>,
    ambiguous_counts: Vec<u32>,
}

impl<'a> OldImage<'a> {
    fn new(
        derived: &'a derived::Derived,
        records: &[FileRecord],
        counts: &[usize],
    ) -> Option<Self> {
        let files = derived.files();
        if files.len() != records.len() {
            return None;
        }
        let old_total = derived.symbol_count();
        let path_mask: u64 = (1u64 << STABLE_PATH_BITS) - 1;
        let mut file_order: Vec<usize> = (0..records.len()).collect();
        file_order.sort_by(|&left, &right| {
            let segment = |index: usize| {
                stable_segment(
                    (xxhash_rust::xxh3::xxh3_64(records[index].path.as_bytes()) & path_mask)
                        << STABLE_SYMBOL_BITS,
                )
            };
            segment(left)
                .cmp(&segment(right))
                .then_with(|| records[left].path.cmp(&records[right].path))
        });
        let mut file_forward = vec![0u32; records.len()];
        let mut file_inverse = vec![0u32; records.len()];
        for (position, &old) in file_order.iter().enumerate() {
            file_forward[old] = position as u32;
            file_inverse[position] = old as u32;
        }
        // Old per-file symbol counts from the image; a dirty file's count may have
        // moved (tier 2), shifting every later graph id. Clean files keep theirs.
        let mut old_counts = vec![0usize; records.len()];
        for (permuted, file) in files.iter().enumerate() {
            old_counts[file_inverse[permuted] as usize] = file.symbol_count as usize;
        }
        let mut base_old = Vec::with_capacity(records.len());
        let mut running_old = 0u32;
        for &count in &old_counts {
            base_old.push(running_old);
            running_old += count as u32;
        }
        let mut base = Vec::with_capacity(records.len());
        let mut running = 0u32;
        for &count in counts {
            base.push(running);
            running += count as u32;
        }
        let symbol_count = running as usize;
        let mut symbol_forward = vec![0u32; old_total];
        let mut symbol_inverse = vec![0u32; old_total];
        let mut position = 0usize;
        for &old in &file_order {
            for local in 0..old_counts[old] {
                symbol_forward[base_old[old] as usize + local] = position as u32;
                symbol_inverse[position] = base_old[old] + local as u32;
                position += 1;
            }
        }
        // Permuted node -> old graph node -> new graph node (identity preserved by
        // (file, local index), which clean files keep).
        let to_new = |old_graph: u32| -> u32 {
            if (old_graph as usize) < old_total {
                let file = base_old.partition_point(|&start| start <= old_graph) - 1;
                base[file] + (old_graph - base_old[file])
            } else {
                symbol_count as u32 + (old_graph as usize - old_total) as u32
            }
        };
        let inverse_node = |node: u32| -> u32 {
            let old_graph = if (node as usize) < old_total {
                symbol_inverse[node as usize]
            } else {
                old_total as u32 + file_inverse[node as usize - old_total]
            };
            to_new(old_graph)
        };
        let file_of = |node: u32, base: &[u32]| -> usize {
            if (node as usize) < symbol_count {
                base.partition_point(|&start| start <= node) - 1
            } else {
                node as usize - symbol_count
            }
        };
        let mut evidence: Vec<Vec<(u32, u32, Name, SiteKind)>> = vec![Vec::new(); records.len()];
        for site in derived.sites() {
            let Some(kind) = site.kind() else { continue };
            let node = inverse_node(site.node);
            evidence[file_of(node, &base)].push((
                node,
                site.line,
                Name::new(derived.string(site.name)),
                kind,
            ));
        }
        let mut stale: Vec<Vec<(u32, u32, Name)>> = vec![Vec::new(); records.len()];
        for entry in derived.stale() {
            let node = inverse_node(entry[0]);
            stale[file_of(node, &base)].push((node, entry[1], Name::new(derived.string(entry[2]))));
        }
        let mut ambiguous_names: Vec<Vec<Name>> = vec![Vec::new(); records.len()];
        for &[file, name] in derived.ambiguous_by_file() {
            ambiguous_names[file_inverse[file as usize] as usize]
                .push(Name::new(derived.string(name)));
        }
        let mut ambiguous_counts = vec![0u32; records.len()];
        for (permuted, file) in files.iter().enumerate() {
            ambiguous_counts[file_inverse[permuted] as usize] = file.ambiguous;
        }
        Some(Self {
            derived,
            base,
            base_old,
            counts: counts.to_vec(),
            symbol_forward,
            symbol_inverse,
            file_forward,
            file_inverse,
            symbol_count,
            old_symbol_count: old_total,
            evidence,
            stale,
            ambiguous_names,
            ambiguous_counts,
        })
    }

    fn inverse_node(&self, node: u32) -> u32 {
        let old_graph = if (node as usize) < self.old_symbol_count {
            self.symbol_inverse[node as usize]
        } else {
            self.old_symbol_count as u32 + self.file_inverse[node as usize - self.old_symbol_count]
        };
        if (old_graph as usize) < self.old_symbol_count {
            let file = self.base_old.partition_point(|&start| start <= old_graph) - 1;
            self.base[file] + (old_graph - self.base_old[file])
        } else {
            self.symbol_count as u32 + (old_graph as usize - self.old_symbol_count) as u32
        }
    }
}

impl resolve::CleanResolution for OldImage<'_> {
    fn edges(&self, file: u32) -> Vec<Edge> {
        let mut edges = Vec::new();
        let base = self.base[file as usize] as usize;
        let mut push = |source: u32, old: u32| {
            for record in self.derived.outgoing(old) {
                let target = self.inverse_node(record.node);
                self.derived
                    .visit_occurrences(old, record.node, record, |edge| {
                        edges.push(Edge {
                            source,
                            target,
                            ..edge
                        });
                    });
            }
        };
        let count = self.counts[file as usize];
        for local in 0..count {
            let graph_id = (base + local) as u32;
            let old_id = self.base_old[file as usize] as usize + local;
            push(graph_id, self.symbol_forward[old_id]);
        }
        let file_node = self.symbol_count as u32 + file;
        push(
            file_node,
            self.old_symbol_count as u32 + self.file_forward[file as usize],
        );
        edges
    }

    fn evidence(&self, file: u32) -> Vec<(u32, u32, Name, SiteKind)> {
        self.evidence[file as usize].clone()
    }

    fn ambiguous_names(&self, file: u32) -> Vec<Name> {
        self.ambiguous_names[file as usize].clone()
    }

    fn stale(&self, file: u32) -> Vec<(u32, u32, Name)> {
        self.stale[file as usize].clone()
    }

    fn ambiguous(&self, file: u32) -> u32 {
        self.ambiguous_counts[file as usize]
    }
}

/// Stored file table and meta when both are valid and current; `None` forces a full rebuild.
fn stored_state(workspace: &Workspace) -> Option<(Vec<FileRecord>, Meta)> {
    let meta = workspace.store.read_meta().ok()?;
    if meta.root != workspace.root.to_string_lossy()
        || meta.binary_version.is_empty()
        || meta.extraction_version != extract::extraction_version()
    {
        return None;
    }
    let files = workspace.store.read_files().ok()?;
    Some((files, meta))
}

/// Rewrites every shard holding a changed or deleted file; a shard that fails to open is rebuilt
/// from all of its files. Returns the bytes written and the facts of the rewritten shards.
fn write_shards(
    workspace: &Workspace,
    changes: &ChangeSet,
    extracted: Vec<Option<Box<Facts>>>,
    rebuilt: bool,
) -> Result<(u64, KnownFacts), AppError> {
    let store = &workspace.store;
    let mut affected: BTreeSet<usize> = changes
        .changed
        .iter()
        .map(|&index| store::shard_of(&changes.records[index].path))
        .chain(changes.deleted.iter().map(|path| store::shard_of(path)))
        .collect();
    if rebuilt {
        affected = (0..SHARDS).collect();
    }
    let changed: BTreeSet<&str> = changes
        .changed
        .iter()
        .map(|&index| changes.records[index].path.as_str())
        .collect();
    let mut extracted = changes.changed.iter().copied().zip(extracted).peekable();
    let mut members: BTreeMap<usize, Vec<ShardMember<'_>>> = BTreeMap::new();
    for (index, record) in changes.records.iter().enumerate() {
        let given = extracted.next_if(|(changed, _)| *changed == index);
        if !record.role.is_extracted() {
            continue;
        }
        let shard = store::shard_of(&record.path);
        if affected.contains(&shard) {
            members
                .entry(shard)
                .or_default()
                .push((record, given.and_then(|(_, facts)| facts)));
        }
    }
    // Shards are independent: deflating and writing them in parallel keeps every core busy across
    // shard boundaries (a full build touches all 64).
    let work: Vec<_> = affected
        .into_iter()
        .map(|shard| (shard, members.remove(&shard).unwrap_or_default()))
        .collect();
    let written: Vec<Result<_, AppError>> = work
        .into_par_iter()
        .map(|(shard, files)| {
            let needs_stored = files.iter().any(|(_, given)| given.is_none());
            let mut old: HashMap<String, (u128, Facts)> = if rebuilt || !needs_stored {
                HashMap::new()
            } else {
                match store.read_shard(shard) {
                    Ok(entries)
                        if entries.len() == files.len()
                            && entries
                                .iter()
                                .zip(&files)
                                .all(|((path, _, _), (file, _))| path == &file.path) =>
                    {
                        entries
                            .into_iter()
                            .map(|(path, content_hash, facts)| (path, (content_hash, facts)))
                            .collect()
                    }
                    Err(OpenError::Missing | OpenError::Invalid(_) | OpenError::Io(_)) => {
                        HashMap::new()
                    }
                    Ok(_) => HashMap::new(),
                }
            };
            let (records, given): (Vec<&FileRecord>, Vec<Option<Box<Facts>>>) =
                files.into_iter().unzip();
            let reusable: Vec<Option<Box<Facts>>> = records
                .iter()
                .zip(given)
                .map(|(record, given)| {
                    given.or_else(|| match old.remove(&record.path) {
                        Some((content_hash, facts))
                            if content_hash == record.hash
                                && !changed.contains(record.path.as_str()) =>
                        {
                            Some(Box::new(facts))
                        }
                        _ => None,
                    })
                })
                .collect();
            let facts: Vec<Facts> = records
                .par_iter()
                .zip(reusable.into_par_iter())
                .map(|(record, cached)| match cached {
                    Some(facts) => Ok(*facts),
                    None => extract_file(workspace, record),
                })
                .collect::<Result<_, AppError>>()?;
            let entries: Vec<(&str, u128, &Facts)> = records
                .iter()
                .zip(facts.iter())
                .map(|(record, facts)| (record.path.as_str(), record.hash, facts))
                .collect();
            let written = store
                .write_shard(shard, &entries)
                .map_err(AppError::index_io(format!("write fact shard {shard:02}")))?;
            Ok((shard, written, facts))
        })
        .collect();
    let mut total = 0;
    let mut known = no_known_facts();
    for result in written {
        let (shard, bytes, facts) = result?;
        total += bytes;
        known[shard] = Some(facts);
    }
    Ok((total, known))
}

/// A parser fault on one malformed file costs that file's facts, never the index; other files
/// stay answerable when this one is unreadable, and the coverage note names it.
fn extract_source(record: &FileRecord, content: Option<&[u8]>) -> Facts {
    let Some(content) = content else {
        return Facts {
            coverage: Coverage::Unreadable,
            ..Facts::default()
        };
    };
    let mut facts =
        std::panic::catch_unwind(|| extract::extract(record, content)).unwrap_or_else(|_| Facts {
            coverage: Coverage::Failed,
            ..Facts::default()
        });
    facts.shrink_to_fit();
    facts
}

/// Reads and extracts a file a stored shard could not provide.
fn extract_file(workspace: &Workspace, record: &FileRecord) -> Result<Facts, AppError> {
    let content = match std::fs::read(workspace.root.join(&record.path)) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return Ok(extract_source(record, None));
        }
        Err(error) => return Err(AppError::io(format!("read source {}", record.path))(error)),
    };
    if xxhash_rust::xxh3::xxh3_128(&content) != record.hash {
        return Err(AppError::Invalid(format!(
            "source changed while indexing {}; retry",
            record.path
        )));
    }
    Ok(extract_source(record, Some(&content)))
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::store::Store;
    use crate::infra::testdir::TestDir;

    fn workspace(dir: &TestDir) -> Workspace {
        Workspace {
            root: dir.path().join("root"),
            store: Store::new(dir.path().join("index")),
            default_base: None,
        }
    }

    #[test]
    fn a_writing_refresh_removes_leftovers_of_killed_writers()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-temp")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let derived = dir.write("index/.derived.tmp.99.0", "partial")?;
        let shard = dir.write("index/facts/.00.tmp.99.0", "partial")?;
        let kept = dir.write("index/keep.tmp", "kept")?;
        assert_eq!(refresh(&workspace, Mode::Write)?.bytes_written, 0);
        assert!(derived.exists() && shard.exists());
        dir.write("root/a.go", "package a\n\nfunc A() {}\n")?;
        assert!(refresh(&workspace, Mode::Write)?.changed == 1);
        assert!(!derived.exists() && !shard.exists());
        assert!(kept.exists());
        Ok(())
    }

    #[test]
    fn first_refresh_builds_then_quiet_refresh_writes_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh")?;
        dir.write("root/a.go", "package a\n")?;
        dir.write("root/docs/x.md", "# X\n")?;
        let workspace = workspace(&dir);
        assert!(matches!(
            refresh(&workspace, Mode::ReadOnly),
            Err(AppError::Stale("index missing"))
        ));
        let first = refresh(&workspace, Mode::Write)?;
        assert!(first.rebuilt && first.files == 2 && first.bytes_written > 0);
        let quiet_or_racy = refresh(&workspace, Mode::Write)?;
        assert_eq!(quiet_or_racy.changed, 0);
        assert!(refresh(&workspace, Mode::ReadOnly).is_ok());
        let shard = store::shard_of("a.go");
        let entries = workspace
            .store
            .read_shard(shard)
            .map_err(|e| e.to_string())?;
        assert!(
            entries
                .iter()
                .any(|(path, _, facts)| path == "a.go" && facts.lines == 1)
        );
        Ok(())
    }

    #[test]
    fn read_only_rejects_metadata_from_a_different_root() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = TestDir::new("refresh-root")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let mut meta = workspace
            .store
            .read_meta()
            .map_err(|error| error.to_string())?;
        meta.root.push_str("-other");
        workspace.store.write_meta(&meta)?;
        assert!(matches!(
            refresh(&workspace, Mode::ReadOnly),
            Err(AppError::Stale(_))
        ));
        assert!(refresh(&workspace, Mode::Write)?.rebuilt);
        Ok(())
    }

    #[test]
    fn read_only_rejects_a_different_binary_or_resolver_version()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-read-only-version")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let mut meta = workspace
            .store
            .read_meta()
            .map_err(|error| error.to_string())?;
        meta.binary_version.push_str("-different");
        workspace.store.write_meta(&meta)?;
        assert!(matches!(
            refresh(&workspace, Mode::ReadOnly),
            Err(AppError::Stale("index stale"))
        ));
        Ok(())
    }

    #[test]
    fn read_only_rejects_a_different_extraction_version() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = TestDir::new("refresh-read-only-extraction")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let mut meta = workspace
            .store
            .read_meta()
            .map_err(|error| error.to_string())?;
        meta.extraction_version += 1;
        workspace.store.write_meta(&meta)?;
        assert!(matches!(
            refresh(&workspace, Mode::ReadOnly),
            Err(AppError::Stale("index missing"))
        ));
        Ok(())
    }

    #[test]
    fn changes_rewrite_only_affected_shards_and_read_only_sees_staleness()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-change")?;
        for index in 0..40 {
            dir.write(&format!("root/f{index}.go"), "package f\n")?;
        }
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        dir.write("root/f3.go", "package f\n\nfunc X() {}\n")?;
        assert!(matches!(
            refresh(&workspace, Mode::ReadOnly),
            Err(AppError::Stale("index stale"))
        ));
        let changed_shard = store::shard_of("f3.go");
        let other = (0..40)
            .map(|index| format!("f{index}.go"))
            .find(|path| store::shard_of(path) != changed_shard)
            .ok_or("no second shard")?;
        let other_path = workspace
            .store
            .dir
            .join(format!("facts/{:02}", store::shard_of(&other)));
        let before = std::fs::metadata(&other_path)?.modified()?;
        let report = refresh(&workspace, Mode::Write)?;
        assert_eq!(
            (report.changed, report.deleted, report.rebuilt),
            (1, 0, false)
        );
        assert_eq!(std::fs::metadata(&other_path)?.modified()?, before);
        let entries = workspace
            .store
            .read_shard(changed_shard)
            .map_err(|e| e.to_string())?;
        assert!(
            entries
                .iter()
                .any(|(path, _, facts)| path == "f3.go" && facts.lines == 3)
        );
        std::fs::remove_file(dir.path().join("root/f3.go"))?;
        let report = refresh(&workspace, Mode::Write)?;
        assert_eq!(report.deleted, 1);
        let entries = workspace
            .store
            .read_shard(changed_shard)
            .map_err(|e| e.to_string())?;
        assert!(entries.iter().all(|(path, _, _)| path != "f3.go"));
        Ok(())
    }

    #[test]
    fn corrupt_shard_is_rebuilt_from_its_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-corrupt")?;
        dir.write("root/a.go", "package a\n")?;
        dir.write("root/b.go", "package b\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let shard = store::shard_of("a.go");
        std::fs::write(
            workspace.store.dir.join(format!("facts/{shard:02}")),
            b"garbage",
        )?;
        dir.write("root/a.go", "package a\n\n")?;
        refresh(&workspace, Mode::Write)?;
        let entries = workspace
            .store
            .read_shard(shard)
            .map_err(|e| e.to_string())?;
        assert!(
            entries
                .iter()
                .any(|(path, _, facts)| path == "a.go" && facts.lines == 2)
        );
        Ok(())
    }

    #[test]
    fn corrupt_file_table_triggers_full_rebuild() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-rebuild")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        std::fs::write(workspace.store.dir.join("files"), b"x")?;
        let report = refresh(&workspace, Mode::Write)?;
        assert!(report.rebuilt);
        assert_eq!(
            workspace
                .store
                .read_files()
                .map_err(|e| e.to_string())?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn vanished_source_fails_extraction_instead_of_writing_empty_facts()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-source-error")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let records = workspace.store.read_files().map_err(|e| e.to_string())?;
        let shard = workspace
            .store
            .dir
            .join(format!("facts/{:02}", store::shard_of("a.go")));
        let before = std::fs::read(&shard)?;
        std::fs::remove_file(workspace.root.join("a.go"))?;
        let changes = ChangeSet {
            records,
            changed: vec![0],
            ..ChangeSet::default()
        };
        let error = write_shards(&workspace, &changes, Vec::new(), false)
            .err()
            .ok_or("expected source error")?;
        assert!(error.to_string().contains("read source a.go"));
        assert!(std::fs::read(shard)? == before);
        Ok(())
    }

    #[test]
    fn source_changed_after_scan_does_not_publish_mismatched_facts()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-source-race")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let records = workspace.store.read_files().map_err(|e| e.to_string())?;
        let shard = workspace
            .store
            .dir
            .join(format!("facts/{:02}", store::shard_of("a.go")));
        let before = std::fs::read(&shard)?;
        dir.write("root/a.go", "package changed\n")?;
        let changes = ChangeSet {
            records,
            changed: vec![0],
            ..ChangeSet::default()
        };
        let error = write_shards(&workspace, &changes, Vec::new(), false)
            .err()
            .ok_or("expected race error")?;
        assert!(
            error
                .to_string()
                .contains("source changed while indexing a.go")
        );
        assert!(std::fs::read(shard)? == before);
        Ok(())
    }

    #[test]
    fn incomplete_generation_is_rejected_even_if_extraction_version_matches()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("refresh-incomplete-version")?;
        dir.write("root/a.go", "package a\n")?;
        let workspace = workspace(&dir);
        refresh(&workspace, Mode::Write)?;
        let mut meta = workspace.store.read_meta().map_err(|e| e.to_string())?;
        meta.binary_version.clear();
        workspace.store.write_meta(&meta)?;
        assert!(stored_state(&workspace).is_none());
        Ok(())
    }
}
