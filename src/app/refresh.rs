//! Index refresh: lock, scan, extract changed files, rewrite changed shards, file table and meta
//! (`docs/documentation.md`, Architecture).

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use super::error::AppError;
use super::workspace::Workspace;
use crate::domain::corpus::{ChangeSet, DirFingerprint, FileRecord, RuleInput};
use crate::domain::facts::{Coverage, Facts};
use crate::domain::graph::{Edge, STABLE_SEGMENTS, SiteKind};
use crate::domain::name::Name;
use crate::domain::role::Role;
use crate::extract;
use crate::infra::alloc_stats::{self, stage};
use crate::infra::lock::{self, WriterLock};
use crate::infra::scan;
use crate::infra::store::container::Kind;
use crate::infra::store::derived;
use crate::infra::store::{self, Meta, PackedShard, SHARDS};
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
    let scan_start = now_ns();
    let meta = Meta {
        extraction_version: extract::extraction_version(),
        binary_version: derive_version(),
        root: workspace.root.to_string_lossy().into_owned(),
        write_time_ns: scan_start,
    };
    // Before the long part: a build that is stopped leaves a folder that names its project.
    let mut begun = 0;
    if rebuilt {
        begun = invalidate_meta(workspace, &meta)?;
    }
    // Only the image for this resolver can supply fingerprints or unchanged outcomes.
    let derived_valid = previous
        .as_ref()
        .is_some_and(|(_, stored_meta)| stored_meta.binary_version == meta.binary_version)
        && store.has_valid_header("derived", Kind::Image);
    let (stored, write_time_ns) = previous.map_or((Vec::new(), 0), |(stored, meta)| {
        (stored, meta.write_time_ns)
    });
    let derived_for_scan = if derived_valid {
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
        bytes_written: begun,
    };
    if changes.is_empty() && !rebuilt && derived_valid {
        // The process ends soon: freeing thousands of records would only delay the answer.
        std::mem::forget(changes);
        std::mem::forget(stored);
        return Ok(report);
    }
    stage("scan");
    store.remove_temp_leftovers();
    if !rebuilt && (changes.has_content_changes() || !derived_valid) {
        report.bytes_written += invalidate_meta(workspace, &meta)?;
    }
    let delta = derived_for_scan.and_then(|derived| delta_plan(derived, &changes));
    let extracted = std::mem::take(&mut changes.facts);
    let (written, known) = write_shards(workspace, &changes, extracted, rebuilt)?;
    report.bytes_written += written;
    stage("shards");
    if changes.has_content_changes() || rebuilt || !derived_valid {
        report.bytes_written += write_derived(
            workspace,
            &changes.records,
            known,
            delta.as_ref(),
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

/// Open once for the quiet check and delta planning. A failed open requires a walk
/// and prevents reconstruction from this image.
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

struct ShardMember<'a> {
    record: &'a FileRecord,
    changed: bool,
    facts: Option<Box<Facts>>,
}

fn no_known_facts() -> KnownFacts {
    (0..SHARDS).map(|_| None).collect()
}

fn surface_hash(record: &FileRecord, facts: Option<&Facts>) -> u64 {
    match facts {
        Some(facts) => resolve::surface_hash(facts, record.file_type),
        None => resolve::surface_hash(&Facts::default(), record.file_type),
    }
}

/// Resolves the facts of every file and writes the `derived` file. With a delta
/// plan only the changed files are resolved; the outcomes of the others come from
/// the previous image (see [`delta_plan`]).
fn write_derived(
    workspace: &Workspace,
    records: &[FileRecord],
    known: KnownFacts,
    delta: Option<&Delta>,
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
                .write_shard(
                    shard,
                    &PackedShard::new(&entries).map_err(AppError::index_io("pack facts"))?,
                )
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
    let mut facts: Vec<Option<Box<Facts>>> = records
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
    let all_hashes = match delta {
        Some(plan) => Cow::Borrowed(plan.hashes.as_slice()),
        None => Cow::Owned(
            facts
                .iter()
                .zip(records)
                .map(|(facts, record)| surface_hash(record, facts.as_deref()))
                .collect::<Vec<_>>(),
        ),
    };
    // Behind the hashes: these methods follow from the constants of other files.
    resolve::declare_made(records, &mut facts);
    let clean = delta.and_then(|plan| Some((&plan.changed, OldImage::new(plan, &facts)?)));
    // Equal surfaces and counts keep every node number, so most search postings stay as they are.
    let reuse = clean
        .as_ref()
        .map(|(changed, old)| derived::search_reuse::Reuse {
            old: old.derived,
            changed: changed.iter().copied().collect(),
        });
    let graph = match &clean {
        Some((changed, old)) => resolve::build_with_clean(records, facts, changed, old),
        None => resolve::build(records, facts),
    };
    stage("resolve");
    let written = derived::build_image(
        graph,
        &all_hashes,
        dir_fingerprints,
        rule_inputs,
        reuse.as_ref(),
        |sections| {
            stage("derive");
            workspace.store.write_derived(sections)
        },
    );
    written
        .map(|bytes| bytes + recovered_bytes)
        .map_err(AppError::index_io("write derived data"))
}

/// A delta plan (TASK 217): the previous image, the changed files and the per-file surface
/// hashes in records order. It applies when no changed file altered anything another file can
/// read, so the stored outcomes of the unchanged files are exact.
///
/// Everything else resolves the whole root on the same mapped data: a rebuild; added or deleted
/// files; a changed file that can carry manifest facts (by file kind, parseable or not); a
/// changed role, file type or surface; a section the plan reads that fails verification.
/// Resolving a subset after a surface change saved at most 2 ms on 7500 files and missed files
/// that depend on it through other files.
struct Delta {
    derived: derived::Derived,
    changed: BTreeSet<u32>,
    hashes: Vec<u64>,
    file_forward: Vec<u32>,
    file_inverse: Vec<u32>,
}

fn delta_plan(derived: derived::Derived, changes: &ChangeSet) -> Option<Delta> {
    let records = &changes.records;
    if changes.changed.is_empty()
        || !changes.deleted.is_empty()
        || changes.changed.len() != changes.facts.len()
    {
        return None;
    }
    // A manifest can lose all parsed facts. Gate on the file kind too.
    for (&index, facts) in changes.changed.iter().zip(&changes.facts) {
        let record = &records[index];
        let name = crate::domain::role::file_name(&record.path);
        if record.role == Role::Manifest
            || (record.role == Role::Config
                && (extract::manifest::is_project_config(name)
                    || extract::manifest::is_deno_config(name)))
            || facts.as_ref().is_some_and(|facts| facts.manifest.is_some())
        {
            return None;
        }
    }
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
    // Record the verified permutation here. Reconstructing it later would hash and
    // sort the same paths again.
    let mut file_forward = Vec::with_capacity(records.len());
    let mut file_inverse = vec![0u32; records.len()];
    let mut hashes_records_order = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let permuted = by_path.remove(record.path.as_str())?;
        let old = &files[permuted];
        if old.role != record.role as u8
            || old.file_type != record.file_type.map_or(0, |file_type| file_type as u8)
        {
            return None;
        }
        file_forward.push(permuted as u32);
        file_inverse[permuted] = index as u32;
        hashes_records_order.push(hashes[permuted]);
    }
    for (&index, facts) in changes.changed.iter().zip(&changes.facts) {
        if hashes_records_order[index] != surface_hash(&records[index], facts.as_deref()) {
            return None;
        }
    }
    let segments: Vec<usize> = (0..STABLE_SEGMENTS).collect();
    if !derived.verify_reconstruction_sections(&segments) {
        return None;
    }
    Some(Delta {
        derived,
        changed: changes.changed.iter().map(|&index| index as u32).collect(),
        file_forward,
        file_inverse,
        hashes: hashes_records_order,
    })
}

/// Clean files' outcomes reconstructed from the previous image (permuted numbering)
/// into graph numbering, which both builds share: the surfaces are equal. Returns `None` when the
/// symbol counts differ, which resolves the whole root.
struct OldImage<'a> {
    derived: &'a derived::Derived,
    base: Vec<u32>,
    counts: Vec<usize>,
    symbol_forward: Vec<u32>,
    symbol_inverse: Vec<u32>,
    file_forward: &'a [u32],
    file_inverse: &'a [u32],
    symbol_count: usize,
    evidence: Vec<Vec<(u32, u32, Name, SiteKind)>>,
    stale: Vec<Vec<(u32, u32, Name)>>,
    ambiguous_names: Vec<Vec<Name>>,
    ambiguous_counts: Vec<u32>,
}

impl<'a> OldImage<'a> {
    fn new(plan: &'a Delta, facts: &[Option<Box<Facts>>]) -> Option<Self> {
        let derived = &plan.derived;
        let files = derived.files();
        let file_inverse = &plan.file_inverse;
        let counts: Vec<usize> = facts
            .iter()
            .map(|facts| facts.as_ref().map_or(0, |facts| facts.symbols.len()))
            .collect();
        if files.iter().enumerate().any(|(permuted, file)| {
            counts[file_inverse[permuted] as usize] != file.symbol_count as usize
        }) {
            return None;
        }
        let mut base = Vec::with_capacity(files.len());
        let mut running = 0u32;
        for &count in &counts {
            base.push(running);
            running += count as u32;
        }
        let symbol_count = running as usize;
        if derived.symbol_count() != symbol_count {
            return None;
        }
        let mut symbol_forward = vec![0u32; symbol_count];
        let mut symbol_inverse = vec![0u32; symbol_count];
        let mut position = 0usize;
        for &index in file_inverse {
            let file = index as usize;
            for local in 0..counts[file] {
                symbol_forward[base[file] as usize + local] = position as u32;
                symbol_inverse[position] = base[file] + local as u32;
                position += 1;
            }
        }
        let inverse_node = |node: u32| -> u32 {
            if (node as usize) < symbol_count {
                symbol_inverse[node as usize]
            } else {
                symbol_count as u32 + file_inverse[node as usize - symbol_count]
            }
        };
        let file_of = |node: u32, base: &[u32]| -> usize {
            if (node as usize) < symbol_count {
                base.partition_point(|&start| start <= node) - 1
            } else {
                node as usize - symbol_count
            }
        };
        let mut evidence: Vec<Vec<(u32, u32, Name, SiteKind)>> = vec![Vec::new(); files.len()];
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
        let mut stale: Vec<Vec<(u32, u32, Name)>> = vec![Vec::new(); files.len()];
        for entry in derived.stale() {
            let node = inverse_node(entry[0]);
            stale[file_of(node, &base)].push((node, entry[1], Name::new(derived.string(entry[2]))));
        }
        let mut ambiguous_names: Vec<Vec<Name>> = vec![Vec::new(); files.len()];
        for &[file, name] in derived.ambiguous_by_file() {
            ambiguous_names[file_inverse[file as usize] as usize]
                .push(Name::new(derived.string(name)));
        }
        let mut ambiguous_counts = vec![0u32; files.len()];
        for (permuted, file) in files.iter().enumerate() {
            ambiguous_counts[file_inverse[permuted] as usize] = file.ambiguous;
        }
        Some(Self {
            derived,
            base,
            counts,
            symbol_forward,
            symbol_inverse,
            file_forward: &plan.file_forward,
            file_inverse,
            symbol_count,
            evidence,
            stale,
            ambiguous_names,
            ambiguous_counts,
        })
    }

    fn inverse_node(&self, node: u32) -> u32 {
        if (node as usize) < self.symbol_count {
            self.symbol_inverse[node as usize]
        } else {
            self.symbol_count as u32 + self.file_inverse[node as usize - self.symbol_count]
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
        for symbol in base..base + count {
            push(symbol as u32, self.symbol_forward[symbol]);
        }
        let file_node = self.symbol_count as u32 + file;
        push(
            file_node,
            self.symbol_count as u32 + self.file_forward[file as usize],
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
    let mut affected = [rebuilt; SHARDS];
    if !rebuilt {
        for &index in &changes.changed {
            affected[store::shard_of(&changes.records[index].path)] = true;
        }
        for path in &changes.deleted {
            affected[store::shard_of(path)] = true;
        }
    }
    let whole = affected.iter().all(|&changed| changed);
    let mut changed = changes.changed.iter().copied().peekable();
    let mut extracted = extracted.into_iter();
    let mut members: Vec<Vec<ShardMember<'_>>> = (0..SHARDS).map(|_| Vec::new()).collect();
    for (index, record) in changes.records.iter().enumerate() {
        let edited = changed.next_if_eq(&index).is_some();
        let facts = if edited {
            extracted.next().flatten()
        } else {
            None
        };
        if !record.role.is_extracted() {
            continue;
        }
        let shard = store::shard_of(&record.path);
        if affected[shard] {
            members[shard].push(ShardMember {
                record,
                changed: edited,
                facts,
            });
        }
    }
    // A complete base image shares one encoding for empty shards. An incremental
    // deletion still has to write an empty override to hide the old base entry.
    let work: Vec<_> = members
        .into_iter()
        .enumerate()
        .filter(|(shard, files)| affected[*shard] && (!whole || !files.is_empty()))
        .collect();
    let written: Vec<Result<_, AppError>> = work
        .into_par_iter()
        .map(|(shard, mut files)| {
            // Validate the entire ordered membership before borrowing any old facts.
            if !rebuilt
                && files.iter().any(|file| !file.changed)
                && let Ok(entries) = store.read_shard(shard)
                && entries.len() == files.len()
                && entries
                    .iter()
                    .zip(&files)
                    .all(|((path, _, _), file)| path == &file.record.path)
            {
                for ((_, hash, facts), file) in entries.into_iter().zip(&mut files) {
                    if !file.changed && hash == file.record.hash {
                        file.facts = Some(Box::new(facts));
                    }
                }
            }
            let facts: Vec<Facts> = files
                .par_iter_mut()
                .map(|file| match file.facts.take() {
                    Some(facts) => Ok(*facts),
                    None => extract_file(workspace, file.record),
                })
                .collect::<Result<_, AppError>>()?;
            let entries: Vec<(&str, u128, &Facts)> = files
                .iter()
                .zip(&facts)
                .map(|(file, facts)| (file.record.path.as_str(), file.record.hash, facts))
                .collect();
            let packed = PackedShard::new(&entries).map_err(AppError::index_io("pack facts"))?;
            if whole {
                return Ok((shard, 0, facts, Some(packed)));
            }
            let written = store
                .write_shard(shard, &packed)
                .map_err(AppError::index_io(format!("write fact shard {shard:02}")))?;
            Ok((shard, written, facts, None))
        })
        .collect();
    let mut total = 0;
    let mut known = no_known_facts();
    let mut all = [const { None }; SHARDS];
    for result in written {
        let (shard, bytes, facts, packed) = result?;
        total += bytes;
        known[shard] = Some(facts);
        all[shard] = packed;
    }
    if whole {
        total += store
            .write_all_shards(&all)
            .map_err(AppError::index_io("write facts"))?;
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
    let content = match scan::read_source(&workspace.root.join(&record.path)) {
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
    fn a_body_edit_cannot_reuse_calls_from_an_older_resolver() -> std::io::Result<()> {
        let dir = TestDir::new("refresh-version-edit")?;
        let workspace = workspace(&dir);
        let write = || refresh(&workspace, Mode::Write).map_err(std::io::Error::other);
        let calls = || -> std::io::Result<Vec<String>> {
            let image = load_fingerprints(&workspace)
                .ok_or_else(|| std::io::Error::other("missing image"))?;
            let caller = image
                .symbols_iter()
                .position(|symbol| image.string(symbol.name) == "Caller")
                .ok_or_else(|| std::io::Error::other("missing caller"))?;
            Ok(image
                .outgoing(caller as u32)
                .iter()
                .filter(|edge| edge.kind() == crate::domain::graph::EdgeKind::Calls)
                .filter_map(|edge| image.symbol_at(edge.node as usize))
                .map(|symbol| image.string(symbol.name).to_owned())
                .collect())
        };
        let source = |target: &str| {
            format!(
                "package p\nfunc Old() {{}}\nfunc Current() {{}}\nfunc Caller() {{ {target}() }}\n"
            )
        };
        dir.write("root/a.go", &source("Old"))?;
        dir.write("root/b.go", "package p\nfunc Value() int { return 1 }\n")?;
        write()?;
        assert_eq!(calls()?, ["Old"]);
        let image = workspace.store.dir.join("derived");
        let previous = dir.path().join("previous");
        std::fs::rename(&image, &previous)?;
        dir.write("root/a.go", &source("Current"))?;
        write()?;
        assert_eq!(calls()?, ["Current"]);

        // An older resolver can disagree about a call even with the same symbol layout.
        std::fs::rename(&image, dir.path().join("current"))?;
        std::fs::rename(previous, image)?;
        let mut meta = workspace
            .store
            .read_meta()
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        meta.binary_version.push_str("-older");
        workspace.store.write_meta(&meta)?;
        dir.write("root/b.go", "package p\nfunc Value() int { return 123 }\n")?;
        assert_eq!(write()?.changed, 1);
        assert_eq!(calls()?, ["Current"]);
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
        let facts = workspace.store.dir.join("facts");
        let names = || -> std::io::Result<BTreeSet<String>> {
            std::fs::read_dir(&facts)?
                .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
                .collect()
        };
        assert_eq!(names()?, BTreeSet::from([store::BASE.to_owned()]));
        let other_path = facts.join(store::BASE);
        let before = std::fs::metadata(&other_path)?.modified()?;
        let report = refresh(&workspace, Mode::Write)?;
        assert_eq!(
            (report.changed, report.deleted, report.rebuilt),
            (1, 0, false)
        );
        assert_eq!(std::fs::metadata(&other_path)?.modified()?, before);
        let single = format!("{changed_shard:02}");
        assert_eq!(names()?, BTreeSet::from([single, store::BASE.to_owned()]));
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
        // A full build gathers every shard again.
        std::fs::write(workspace.store.dir.join("files"), b"x")?;
        assert!(refresh(&workspace, Mode::Write)?.rebuilt);
        assert_eq!(names()?, BTreeSet::from([store::BASE.to_owned()]));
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
        let shard = workspace.store.dir.join("facts").join(store::BASE);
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
        let single = format!("facts/{:02}", store::shard_of("a.go"));
        assert!(!workspace.store.dir.join(single).exists());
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
        let shard = workspace.store.dir.join("facts").join(store::BASE);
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
        let single = format!("facts/{:02}", store::shard_of("a.go"));
        assert!(!workspace.store.dir.join(single).exists());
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
