//! macOS directory walk over `getattrlistbulk`: one call returns a directory's names and metadata,
//! so an unchanged tree costs no per-file `lstat` and no failed probes for rule files. The rules
//! and pruning match [`super::walk`]; anything unusual returns `None` and leaves the tree to the
//! portable walker: a `.git` file, an unreadable or invalid rule file, an entry-level error, a file
//! system without bulk attributes.

use std::ffi::{CString, OsStr};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rayon::prelude::*;
use rayon::slice::ParallelSliceMut;
use xxhash_rust::xxh3::Xxh3;

use super::walk::{IGNORE_FILES, PRUNED_NAMES};
use crate::domain::corpus::{DirFingerprint, FileIdentity, RuleInput, Stat};
use crate::infra::store::derived::{DirFpRecord, RuleInputRecord};

const ATTR_CMN_ERROR: libc::attrgroup_t = 0x2000_0000;
const VREG: u32 = 1;
const VDIR: u32 = 2;
const BUFFER_BYTES: usize = 128 * 1024;

/// The rule files of one directory, linked to those above it.
struct Level {
    parent: Option<Arc<Level>>,
    custom: Option<Gitignore>,
    git: Option<Gitignore>,
    exclude: Option<Gitignore>,
    has_git: bool,
}

impl Level {
    /// `.silphscopeignore` wins over `.gitignore`, which wins over `.git/info/exclude`; within
    /// one kind the deepest directory decides, and Git's own rules stop at the repository root.
    fn matched(&self, path: &Path, is_dir: bool) -> Match<()> {
        let (mut custom, mut git, mut exclude) = (Match::None, Match::None, Match::None);
        let mut saw_git = false;
        let mut level = Some(self);
        while let Some(current) = level {
            let probe = |rules: &Option<Gitignore>, found: &mut Match<()>| {
                if found.is_none()
                    && let Some(rules) = rules
                {
                    *found = rules.matched(path, is_dir).map(|_| ());
                }
            };
            probe(&current.custom, &mut custom);
            if !saw_git {
                probe(&current.git, &mut git);
                probe(&current.exclude, &mut exclude);
            }
            saw_git |= current.has_git;
            level = current.parent.as_deref();
        }
        custom.or(git).or(exclude)
    }

    fn has_rules(&self) -> bool {
        let mut level = Some(self);
        while let Some(current) = level {
            if current.custom.is_some() || current.git.is_some() || current.exclude.is_some() {
                return true;
            }
            level = current.parent.as_deref();
        }
        false
    }
}

thread_local! {
    static RULE_BUFFER: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Streams a rule file's content hash; `None` when it cannot be read whole.
fn hash_file(path: &Path) -> Option<u128> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Xxh3::new();
    RULE_BUFFER.with_borrow_mut(|buffer| {
        buffer.resize(65536, 0);
        loop {
            match file.read(buffer) {
                Ok(0) => break,
                Ok(read) => hasher.update(&buffer[..read]),
                Err(_) => return None,
            }
        }
        Some(hasher.digest128())
    })
}

fn ns_of(seconds: i64, nanos: i64) -> i64 {
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// Records one consulted rule file for the quiet check (TASK 232), once per path.
/// An unreadable present file records a size no real metadata matches, so the
/// quiet check falls back to the entry-level walk instead of trusting it.
fn capture(
    inputs: &Mutex<Vec<RuleInput>>,
    path: PathBuf,
    global: bool,
    config: bool,
    hash_content: bool,
) {
    let (text, home_rel) = if global || config {
        #[allow(deprecated)]
        home_form(&path, std::env::home_dir().as_deref())
    } else {
        (path.to_string_lossy().into_owned(), false)
    };
    let mut guard = inputs
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.iter_mut().find(|input| input.path == text) {
        // One file can be both the resolved excludes file and a config
        // candidate; a single record then carries both kinds.
        existing.global |= global;
        existing.config |= config;
        existing.home_rel |= home_rel;
        return;
    }
    let mut record = RuleInput {
        path: text,
        size: 0,
        mtime_ns: 0,
        ctime_ns: 0,
        device: 0,
        inode: 0,
        hash: 0,
        present: false,
        global,
        config,
        home_rel,
    };
    if let Ok(metadata) = std::fs::metadata(&path) {
        record.present = true;
        record.size = metadata.len();
        // Special files carry volatile timestamps (see `rule_matches`):
        // storing them would bake process-time noise into the image.
        if metadata.is_file() || metadata.is_dir() {
            record.mtime_ns = ns_of(metadata.mtime(), metadata.mtime_nsec());
            record.ctime_ns = ns_of(metadata.ctime(), metadata.ctime_nsec());
        }
        record.device = metadata.dev();
        record.inode = metadata.ino();
        if hash_content && metadata.is_file() {
            match hash_file(&path) {
                Some(hash) => record.hash = hash,
                None => record.size = u64::MAX,
            }
        }
    } else if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        // A dangling link where a rule file is expected: present but unhashable.
        record.present = true;
        record.size = u64::MAX;
        record.mtime_ns = ns_of(metadata.mtime(), metadata.mtime_nsec());
        record.ctime_ns = ns_of(metadata.ctime(), metadata.ctime_nsec());
        record.device = metadata.dev();
        record.inode = metadata.ino();
    }
    guard.push(record);
}

/// The rule files `listed` says exist in `dir`; `None` sends the tree to the portable walker.
fn level_of(
    dir: &Path,
    parent: Option<Arc<Level>>,
    gitignore: bool,
    custom: [bool; 2],
    dot_git: Option<bool>,
    inputs: &Mutex<Vec<RuleInput>>,
) -> Option<Arc<Level>> {
    let rules = |files: &[PathBuf]| -> Option<Gitignore> {
        let mut builder = GitignoreBuilder::new(dir);
        for file in files {
            if builder.add(file).is_some() {
                return None;
            }
        }
        builder.build().ok()
    };
    let custom: Vec<PathBuf> = IGNORE_FILES
        .iter()
        .zip(custom)
        .filter(|(_, present)| *present)
        .map(|(name, _)| dir.join(name))
        .collect();
    let exclude = match dot_git {
        // A `.git` file points to a linked work tree: the portable walker resolves it.
        Some(false) => return None,
        Some(true) => {
            let file = dir.join(".git/info/exclude");
            capture(inputs, file.clone(), false, false, true);
            if file.is_file() {
                Some(rules(&[file])?)
            } else {
                None
            }
        }
        None => None,
    };
    Some(Arc::new(Level {
        parent,
        custom: if custom.is_empty() {
            None
        } else {
            for file in &custom {
                capture(inputs, file.clone(), false, false, true);
            }
            Some(rules(&custom)?)
        },
        git: if gitignore {
            capture(inputs, dir.join(".gitignore"), false, false, true);
            Some(rules(&[dir.join(".gitignore")])?)
        } else {
            None
        },
        exclude,
        has_git: dot_git.is_some(),
    }))
}

/// Rule files of the root's ancestors, outermost first. Every ancestor's rule
/// candidates are captured, present or absent: an ancestor outside the root has
/// no directory fingerprint to catch a newly appearing rule file.
fn ancestor_levels(root: &Path, inputs: &Mutex<Vec<RuleInput>>) -> Option<Option<Arc<Level>>> {
    let mut ancestors: Vec<&Path> = root.ancestors().skip(1).collect();
    ancestors.reverse();
    let mut level = None;
    for dir in ancestors {
        let git = std::fs::symlink_metadata(dir.join(".git"))
            .ok()
            .map(|metadata| metadata.is_dir());
        let gitignore = dir.join(".gitignore").is_file();
        let custom = IGNORE_FILES.map(|name| dir.join(name).is_file());
        capture(inputs, dir.join(".gitignore"), false, false, true);
        for name in IGNORE_FILES {
            capture(inputs, dir.join(name), false, false, true);
        }
        capture(inputs, dir.join(".git"), false, false, false);
        if git.is_some() || gitignore || custom.contains(&true) {
            level = Some(level_of(dir, level, gitignore, custom, git, inputs)?);
        }
    }
    Some(level)
}

struct Walk<'a> {
    excluded: &'a [PathBuf],
    global: Gitignore,
    found: Mutex<Vec<Stat>>,
    dirs: Mutex<Vec<DirFingerprint>>,
    inputs: Mutex<Vec<RuleInput>>,
    fallback: AtomicBool,
}

/// One bulk walk's files plus the fingerprint side data (TASK 232).
pub struct BulkOutput {
    pub files: Vec<Stat>,
    pub dirs: Vec<DirFingerprint>,
    pub inputs: Vec<RuleInput>,
}

impl Walk<'_> {
    fn give_up(&self) {
        self.fallback.store(true, Ordering::Relaxed);
    }

    fn visit<'scope>(
        &'scope self,
        scope: &rayon::Scope<'scope>,
        dir: PathBuf,
        relative: String,
        parent: Option<Arc<Level>>,
        parent_has_go_mod: bool,
    ) {
        if self.fallback.load(Ordering::Relaxed) {
            return;
        }
        let Listing {
            entries,
            denied,
            fingerprint,
            latest_ns,
        } = match list(&dir) {
            Ok(listing) => listing,
            Err(_) => return self.give_up(),
        };
        self.dirs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(DirFingerprint {
                path: relative.clone(),
                fingerprint,
                latest_ns,
                valid: !denied,
            });
        if denied {
            if relative.is_empty() {
                return self.give_up();
            }
            self.push(vec![Stat {
                path: format!("{relative}/"),
                size: 0,
                mtime_ns: 0,
                identity: None,
            }]);
            return;
        }
        let has = |name: &[u8]| entries.iter().any(|entry| entry.name == name);
        let is_root = relative.is_empty();
        if !is_root
            && (has(b"CACHEDIR.TAG")
                || has(b"pyvenv.cfg")
                || (dir.file_name() == Some(OsStr::new("vendor"))
                    && parent_has_go_mod
                    && has(b"modules.txt")))
        {
            return;
        }
        let dot_git = entries
            .iter()
            .find(|entry| entry.name == b".git")
            .map(|entry| entry.kind == VDIR);
        let gitignore = has(b".gitignore");
        let custom = IGNORE_FILES.map(|name| has(name.as_bytes()));
        let level = if dot_git.is_some() || gitignore || custom.contains(&true) {
            let Some(level) = level_of(&dir, parent, gitignore, custom, dot_git, &self.inputs)
            else {
                return self.give_up();
            };
            Some(level)
        } else {
            parent
        };
        let has_go_mod = has(b"go.mod");
        let rules = level.as_deref().is_some_and(Level::has_rules);
        let mut files = Vec::new();
        for entry in entries {
            if entry.kind != VREG && entry.kind != VDIR {
                continue;
            }
            let name = OsStr::from_bytes(&entry.name);
            let Some(text) = name.to_str() else {
                continue;
            };
            let is_dir = entry.kind == VDIR;
            if is_dir && PRUNED_NAMES.contains(&text) {
                continue;
            }
            let path = dir.join(name);
            if is_dir && self.excluded.contains(&path) {
                continue;
            }
            let matched = if rules {
                level
                    .as_deref()
                    .map_or(Match::None, |level| level.matched(&path, is_dir))
            } else {
                Match::None
            };
            let ignored = if matched.is_none() {
                self.global.matched(&path, is_dir).is_ignore()
            } else {
                matched.is_ignore()
            };
            if ignored {
                continue;
            }
            let child = if relative.is_empty() {
                text.to_owned()
            } else {
                format!("{relative}/{text}")
            };
            if is_dir {
                let level = level.clone();
                scope.spawn(move |scope| self.visit(scope, path, child, level, has_go_mod));
            } else {
                files.push(Stat {
                    path: child,
                    size: entry.size,
                    mtime_ns: entry.mtime_ns,
                    identity: entry.identity,
                });
            }
        }
        self.push(files);
    }

    fn push(&self, mut files: Vec<Stat>) {
        self.found
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .append(&mut files);
    }
}

/// Files below `root`, sorted by path; `None` when the portable walker has to decide.
#[cfg(test)]
pub fn walk(root: &Path, excluded: &[PathBuf]) -> Option<Vec<Stat>> {
    walk_output(root, excluded).map(|output| output.files)
}

/// [`walk`] plus the per-directory fingerprints and consulted rule inputs.
pub fn walk_output(root: &Path, excluded: &[PathBuf]) -> Option<BulkOutput> {
    let inputs = Mutex::new(Vec::new());
    let parent = ancestor_levels(root, &inputs)?;
    if let Some(global_path) = ignore::gitignore::gitconfig_excludes_path() {
        capture(&inputs, global_path, true, false, true);
    }
    for candidate in config_candidates() {
        capture(&inputs, candidate, false, true, true);
    }
    // Anchored patterns of the global gitignore are relative to the root, not the working directory.
    let (global, error) = GitignoreBuilder::new(root).build_global();
    if error.is_some() {
        return None;
    }
    let walk = Walk {
        excluded,
        global,
        found: Mutex::new(Vec::new()),
        dirs: Mutex::new(Vec::new()),
        inputs,
        fallback: AtomicBool::new(false),
    };
    // Directory syscalls wait on the kernel, and efficiency cores slow the shared queue down. A
    // smaller global pool (`RAYON_NUM_THREADS`) caps it too, so a measurement can run serially.
    let start = root.to_path_buf();
    match rayon::ThreadPoolBuilder::new()
        .num_threads(performance_cores().min(rayon::current_num_threads()))
        .build()
    {
        Ok(pool) => pool.scope(|scope| walk.visit(scope, start, String::new(), parent, false)),
        Err(_) => rayon::scope(|scope| walk.visit(scope, start, String::new(), parent, false)),
    }
    if walk.fallback.load(Ordering::Relaxed) {
        return None;
    }
    let mut files = walk
        .found
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    files.par_sort_unstable_by(|left, right| left.path.cmp(&right.path));
    let mut dirs = walk
        .dirs
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    dirs.par_sort_unstable_by(|left, right| left.path.cmp(&right.path));
    let inputs = walk
        .inputs
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Some(BulkOutput {
        files,
        dirs,
        inputs,
    })
}

/// Fingerprints for folders that the rules hide, so that the quiet check sees their tracked files.
/// The index of Git needs none: whoever writes it changes the time of `.git`.
pub fn watch(root: &Path, folders: Vec<String>, dirs: &mut Vec<DirFingerprint>) {
    let walked = dirs.len();
    for path in folders {
        if dirs[..walked]
            .binary_search_by(|dir| dir.path.cmp(&path))
            .is_ok()
        {
            continue;
        }
        let listing = list(&root.join(&path)).ok();
        dirs.push(DirFingerprint {
            path,
            fingerprint: listing.as_ref().map_or(0, |listing| listing.fingerprint),
            latest_ns: listing.as_ref().map_or(0, |listing| listing.latest_ns),
            valid: listing.is_some_and(|listing| !listing.denied),
        });
    }
    dirs.sort_unstable_by(|left, right| left.path.cmp(&right.path));
}

/// Performance cores of this machine, all logical CPUs where the query fails.
fn performance_cores() -> usize {
    let mut count: libc::c_int = 0;
    let mut size = size_of::<libc::c_int>();
    // SAFETY: the name is NUL-terminated and `count` holds `size` writable bytes.
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.perflevel0.physicalcpu".as_ptr(),
            (&raw mut count).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    usize::try_from(count)
        .ok()
        .filter(|count| status == 0 && *count > 0)
        .unwrap_or_else(rayon::current_num_threads)
}

struct Entry {
    name: Vec<u8>,
    kind: u32,
    size: u64,
    mtime_ns: i64,
    identity: Option<FileIdentity>,
}

struct Listing {
    entries: Vec<Entry>,
    denied: bool,
    fingerprint: u128,
    latest_ns: i64,
}

/// The exact attribute set every bulk listing requests; the fingerprint is only
/// comparable because capture and quiet check ask for identical bytes.
fn bulk_request() -> libc::attrlist {
    libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_ERROR
            | libc::ATTR_CMN_NAME
            | libc::ATTR_CMN_DEVID
            | libc::ATTR_CMN_OBJTYPE
            | libc::ATTR_CMN_MODTIME
            | libc::ATTR_CMN_CHGTIME
            | libc::ATTR_CMN_FILEID,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATALENGTH,
        forkattr: 0,
    }
}

/// Closes the descriptor on every return path.
struct Directory(libc::c_int);

impl Drop for Directory {
    fn drop(&mut self) {
        // SAFETY: the descriptor came from `open` and is closed once, here.
        unsafe { libc::close(self.0) };
    }
}

thread_local! {
    static BUFFER: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// One directory's entries with their metadata.
fn list(dir: &Path) -> io::Result<Listing> {
    let path = CString::new(dir.as_os_str().to_owned().into_vec())?;
    // SAFETY: `path` is a valid NUL-terminated string; the result is checked.
    let descriptor = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::PermissionDenied {
            return Ok(Listing {
                entries: Vec::new(),
                denied: true,
                fingerprint: 0,
                latest_ns: i64::MAX,
            });
        }
        return Err(error);
    }
    let directory = Directory(descriptor);
    let mut request = bulk_request();
    let mut entries = Vec::new();
    let mut hasher = Xxh3::new();
    let mut latest_ns = 0i64;
    BUFFER.with_borrow_mut(|buffer| -> io::Result<()> {
        buffer.resize(BUFFER_BYTES / 8, 0);
        loop {
            // SAFETY: `request` and `buffer` are valid for the sizes given; the kernel writes at
            // most `BUFFER_BYTES` bytes into the 8-byte aligned buffer.
            let count = unsafe {
                libc::getattrlistbulk(
                    directory.0,
                    (&raw mut request).cast(),
                    buffer.as_mut_ptr().cast(),
                    BUFFER_BYTES,
                    0,
                )
            };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                return Ok(());
            }
            let bytes: &[u8] = bytemuck::cast_slice(&buffer[..]);
            let before = entries.len();
            let consumed = parse(bytes, count as usize, &mut entries)
                .ok_or_else(|| io::Error::other("malformed bulk attributes"))?;
            // Only the bytes this call produced belong to the fingerprint; the
            // thread-local buffer tail is stale from earlier listings.
            hasher.update(&bytes[..consumed]);
            for entry in &entries[before..] {
                latest_ns = latest_ns.max(entry.mtime_ns);
                if let Some(identity) = entry.identity {
                    latest_ns = latest_ns.max(identity.change_time_ns);
                }
            }
        }
    })?;
    Ok(Listing {
        entries,
        denied: false,
        fingerprint: hasher.digest128(),
        latest_ns,
    })
}

/// Bytes `count` packed records occupy; `None` when the framing does not fit.
fn framing(bytes: &[u8], count: usize) -> Option<usize> {
    let mut start = 0;
    for _ in 0..count {
        let length = u32_at(bytes, start)? as usize;
        start = start.checked_add(length)?;
        if start > bytes.len() {
            return None;
        }
    }
    Some(start)
}

/// Reads `count` packed records and returns the bytes they consumed; `None` on
/// an entry error or a record it cannot prove complete.
fn parse(bytes: &[u8], count: usize, entries: &mut Vec<Entry>) -> Option<usize> {
    let total = framing(bytes, count)?;
    let mut start = 0;
    for _ in 0..count {
        let length = u32_at(bytes, start)? as usize;
        let record = bytes.get(start..start.checked_add(length)?)?;
        entries.push(parse_record(record)?);
        start += length;
    }
    Some(total)
}

/// The config files the global-excludes resolution consults, in the ignore
/// walker's priority order (TASK 232): `GIT_CONFIG_GLOBAL`, `$HOME/.gitconfig`,
/// the XDG git config, the system config, and the default excludes file.
/// The quiet check compares this candidate set plus each file's hash against
/// the stored inputs instead of re-resolving: `gitconfig_excludes_path`
/// compiles a regex on first use (~1800 allocations in a fresh process),
/// which would dominate the quiet check's allocation budget.
fn config_candidates() -> Vec<PathBuf> {
    #[allow(deprecated)]
    config_candidates_from(|name: &str| std::env::var_os(name), std::env::home_dir())
}

fn config_candidates_from(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Vec<PathBuf> {
    let nonempty = |name: &str| var(name).filter(|value| !value.is_empty());
    let mut candidates = Vec::with_capacity(5);
    if let Some(path) = nonempty("GIT_CONFIG_GLOBAL") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(home) = &home {
        candidates.push(home.join(".gitconfig"));
    }
    let xdg = |leaf: &str| {
        nonempty("XDG_CONFIG_HOME")
            .map(|value| PathBuf::from(value).join(leaf))
            .or_else(|| home.as_ref().map(|home| home.join(".config").join(leaf)))
    };
    if let Some(path) = xdg("git/config") {
        candidates.push(path);
    }
    candidates.push(
        nonempty("GIT_CONFIG_SYSTEM")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/gitconfig")),
    );
    if let Some(path) = xdg("git/ignore") {
        candidates.push(path);
    }
    candidates
}

/// The stored form of a global-resolution path: relative to the home
/// directory when it lies under it, absolute otherwise. The derived image
/// then depends on the resolution's contents, not on where home (or the
/// index) sits; the check resolves the relative form against its own home.
fn home_form(path: &Path, home: Option<&Path>) -> (String, bool) {
    if let Some(home) = home
        && let Ok(stripped) = path.strip_prefix(home)
        && !stripped.as_os_str().is_empty()
    {
        return (stripped.to_string_lossy().into_owned(), true);
    }
    (path.to_string_lossy().into_owned(), false)
}

/// True when the recomputed candidate paths are exactly the stored ones.
/// Compared as sets: stored inputs are sorted by path, and a candidate
/// listed twice by the environment collapses into one stored record.
fn same_candidates(stored: &[&str], current: &[&str]) -> bool {
    current.iter().all(|path| stored.contains(path))
        && stored.iter().all(|candidate| current.contains(candidate))
}

/// True when every stored rule input still matches and every directory's bulk
/// listing hashes to its stored fingerprint (TASK 232). Any doubt — a missing
/// fingerprint, an unreadable directory, a changed rule file — is false and
/// the caller walks entry-level. Buffer order is not contractual, so a
/// reordered listing only costs the entry-level path, never a wrong answer.
pub fn quiet<'a>(
    root: &Path,
    dirs: &[DirFpRecord],
    inputs: &[RuleInputRecord],
    string: &'a (dyn Fn(u32) -> &'a str + Sync),
) -> bool {
    if dirs.is_empty() || dirs.iter().any(|dir| dir.valid == 0) {
        return false;
    }
    // The global-excludes resolution is unchanged iff the config candidate
    // set recomputes to the stored one; the candidates and the resolved
    // excludes file themselves are hash-checked by the rule loop below.
    #[allow(deprecated)]
    let home = std::env::home_dir();
    let stored_candidates: Vec<&str> = inputs
        .iter()
        .filter(|input| input.flags & 4 != 0)
        .map(|input| string(input.path))
        .collect();
    let current: Vec<String> = config_candidates()
        .iter()
        .map(|path| home_form(path, home.as_deref()).0)
        .collect();
    let current_refs: Vec<&str> = current.iter().map(String::as_str).collect();
    if !same_candidates(&stored_candidates, &current_refs) {
        return false;
    }
    if !inputs
        .iter()
        .all(|record| rule_matches(record, string, home.as_deref()))
    {
        return false;
    }
    let Ok(root_path) = CString::new(root.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `root_path` is a valid NUL-terminated string; the result is checked.
    let root_fd = unsafe {
        libc::open(
            root_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return false;
    }
    // Small trees go sequential: up to about this many directories starting the threads costs as
    // much as they save. Every command waits for this check.
    const SEQUENTIAL: usize = 128;
    let matched = if dirs.len() <= SEQUENTIAL {
        chunk_matches(root_fd, dirs, string)
    } else {
        let chunk = (dirs.len() / (rayon::current_num_threads() * 4).max(1)).max(64);
        dirs.par_chunks(chunk)
            .all(|records| chunk_matches(root_fd, records, string))
    };
    // SAFETY: `root_fd` came from `open` above and is closed once, here.
    unsafe { libc::close(root_fd) };
    matched
}

fn rule_matches<'a>(
    record: &RuleInputRecord,
    string: &'a (dyn Fn(u32) -> &'a str + Sync),
    home: Option<&Path>,
) -> bool {
    let stored = string(record.path);
    let joined;
    let path: &Path = if record.flags & 8 != 0 {
        match home {
            Some(home) => {
                joined = home.join(stored);
                &joined
            }
            None => return false,
        }
    } else {
        Path::new(stored)
    };
    let present = record.flags & 1 != 0;
    match std::fs::metadata(path) {
        Err(_) => !present,
        Ok(metadata) => {
            if !present {
                return false;
            }
            let hash = u128::from(record.hash_lo) | u128::from(record.hash_hi) << 64;
            // Special files (devices, fifos) carry no stable timestamps —
            // /dev/null's times move between processes — so for them the
            // identity (device, inode, size) is the whole check (TASK 232).
            let special = !metadata.is_file() && !metadata.is_dir();
            metadata.len() == record.size
                && metadata.dev() == record.device
                && metadata.ino() == record.inode
                && (special
                    || (ns_of(metadata.mtime(), metadata.mtime_nsec()) == record.mtime_ns
                        && ns_of(metadata.ctime(), metadata.ctime_nsec()) == record.ctime_ns))
                && (hash == 0 || hash_file(path) == Some(hash))
        }
    }
}

/// Checks one contiguous run of sorted directory records with a descriptor
/// stack: consecutive paths share opens for their common prefix, so the run
/// costs about one `openat` per directory and no path allocation.
fn chunk_matches<'a>(
    root_fd: libc::c_int,
    records: &[DirFpRecord],
    string: &'a (dyn Fn(u32) -> &'a str + Sync),
) -> bool {
    // Fixed stacks: the quiet check allocates nothing per directory. Paths
    // deeper than the stacks simply fail the check and walk entry-level.
    const MAX_DEPTH: usize = 64;
    let mut stack = [0i32; MAX_DEPTH];
    let mut current: [&str; MAX_DEPTH] = [""; MAX_DEPTH];
    let mut components: [&str; MAX_DEPTH] = [""; MAX_DEPTH];
    let mut stack_len = 1usize;
    let mut current_len = 0usize;
    // SAFETY in the closes below: every stacked descriptor past index 0 was
    // opened by this function and is closed exactly once.
    macro_rules! close_all {
        () => {
            for index in 1..stack_len {
                unsafe { libc::close(stack[index]) };
            }
        };
    }
    stack[0] = root_fd;
    for record in records {
        let relative = string(record.path);
        let mut component_len = 0usize;
        for part in relative.split('/').filter(|part| !part.is_empty()) {
            if component_len >= MAX_DEPTH {
                close_all!();
                return false;
            }
            components[component_len] = part;
            component_len += 1;
        }
        let mut common = 0;
        while common < current_len
            && common < component_len
            && current[common] == components[common]
        {
            common += 1;
        }
        while stack_len > common + 1 {
            stack_len -= 1;
            current_len -= 1;
            unsafe { libc::close(stack[stack_len]) };
        }
        let mut failed = false;
        for &component in &components[common..component_len] {
            let bytes = component.as_bytes();
            if bytes.len() > 255 || stack_len >= MAX_DEPTH {
                failed = true;
                break;
            }
            let mut name = [0u8; 256];
            name[..bytes.len()].copy_from_slice(bytes);
            // SAFETY: `name` is NUL-terminated within its 256 bytes; results are checked.
            let fd = unsafe {
                libc::openat(
                    stack[stack_len - 1],
                    name.as_ptr().cast(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                failed = true;
                break;
            }
            stack[stack_len] = fd;
            stack_len += 1;
            current[current_len] = component;
            current_len += 1;
        }
        let expected = u128::from(record.fp_lo) | u128::from(record.fp_hi) << 64;
        if failed || hash_listing(stack[stack_len - 1]) != Some(expected) {
            close_all!();
            return false;
        }
    }
    close_all!();
    true
}

/// XXH3-128 over one directory's bulk listings, or `None` on any kernel error.
fn hash_listing(fd: libc::c_int) -> Option<u128> {
    let mut request = bulk_request();
    let mut hasher = Xxh3::new();
    BUFFER.with_borrow_mut(|buffer| {
        buffer.resize(BUFFER_BYTES / 8, 0);
        loop {
            // SAFETY: `request` and `buffer` are valid for the sizes given; the kernel writes at
            // most `BUFFER_BYTES` bytes into the 8-byte aligned buffer.
            let count = unsafe {
                libc::getattrlistbulk(
                    fd,
                    (&raw mut request).cast(),
                    buffer.as_mut_ptr().cast(),
                    BUFFER_BYTES,
                    0,
                )
            };
            if count < 0 {
                return None;
            }
            if count == 0 {
                return Some(hasher.digest128());
            }
            let bytes: &[u8] = bytemuck::cast_slice(&buffer[..]);
            let consumed = framing(bytes, count as usize)?;
            hasher.update(&bytes[..consumed]);
        }
    })
}

fn parse_record(record: &[u8]) -> Option<Entry> {
    let mut offset = 4;
    let common = u32_at(record, offset)?;
    let file = u32_at(record, offset + 12)?;
    offset += size_of::<libc::attribute_set_t>();
    if common & ATTR_CMN_ERROR != 0 {
        if u32_at(record, offset)? != 0 {
            return None;
        }
        offset += 4;
    }
    if common & libc::ATTR_CMN_NAME == 0 {
        return None;
    }
    let name_at = offset;
    let name_offset = i32::from_ne_bytes(array_at(record, offset)?);
    let name_length = u32_at(record, offset + 4)? as usize;
    offset += 8;
    let name_start = name_at.checked_add_signed(name_offset as isize)?;
    let name = record.get(name_start..name_start.checked_add(name_length)?)?;
    let name = name.strip_suffix(&[0]).unwrap_or(name).to_vec();
    let mut device = None;
    if common & libc::ATTR_CMN_DEVID != 0 {
        device = Some(i32::from_ne_bytes(array_at(record, offset)?));
        offset += 4;
    }
    if common & libc::ATTR_CMN_OBJTYPE == 0 {
        return None;
    }
    let kind = u32_at(record, offset)?;
    offset += 4;
    let mut time_at = |present: bool| -> Option<Option<(i64, i64)>> {
        if !present {
            return Some(None);
        }
        let seconds = i64::from_ne_bytes(array_at(record, offset)?);
        let nanos = i64::from_ne_bytes(array_at(record, offset + 8)?);
        offset += 16;
        Some(Some((seconds, nanos)))
    };
    let modified = time_at(common & libc::ATTR_CMN_MODTIME != 0)?;
    let changed = time_at(common & libc::ATTR_CMN_CHGTIME != 0)?;
    let mut inode = None;
    if common & libc::ATTR_CMN_FILEID != 0 {
        inode = Some(u64::from_ne_bytes(array_at(record, offset)?));
        offset += 8;
    }
    let mut size = 0;
    if file & libc::ATTR_FILE_DATALENGTH != 0 {
        size = u64::from_ne_bytes(array_at(record, offset)?);
    } else if kind == VREG {
        return None;
    }
    let (seconds, nanos) = match (kind, modified) {
        (VREG, Some(time)) => time,
        (VREG, None) => return None,
        _ => (0, 0),
    };
    let identity = (|| {
        let (seconds, nanos) = changed?;
        let change_time_ns = seconds.checked_mul(1_000_000_000)?.checked_add(nanos)?;
        let inode = inode.filter(|inode| *inode != 0)?;
        (change_time_ns != 0 && (0..1_000_000_000).contains(&nanos)).then_some(FileIdentity {
            device: device? as u64,
            inode,
            change_time_ns,
        })
    })();
    Some(Entry {
        name,
        kind,
        size,
        mtime_ns: seconds.saturating_mul(1_000_000_000).saturating_add(nanos),
        identity,
    })
}

fn array_at<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    array_at(bytes, offset).map(u32::from_ne_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::testdir::TestDir;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    fn intern(paths: &mut Vec<String>, ids: &mut HashMap<String, u32>, path: &str) -> u32 {
        if let Some(&id) = ids.get(path) {
            return id;
        }
        let id = paths.len() as u32;
        paths.push(path.to_owned());
        ids.insert(path.to_owned(), id);
        id
    }

    fn to_records(output: &BulkOutput) -> (Vec<String>, Vec<DirFpRecord>, Vec<RuleInputRecord>) {
        let mut paths: Vec<String> = Vec::new();
        let mut ids: HashMap<String, u32> = HashMap::new();
        let dirs: Vec<DirFpRecord> = output
            .dirs
            .iter()
            .map(|dir| DirFpRecord {
                path: intern(&mut paths, &mut ids, &dir.path),
                valid: u8::from(dir.valid),
                pad: [0; 3],
                fp_lo: dir.fingerprint as u64,
                fp_hi: (dir.fingerprint >> 64) as u64,
            })
            .collect();
        let inputs: Vec<RuleInputRecord> = output
            .inputs
            .iter()
            .map(|input| RuleInputRecord {
                path: intern(&mut paths, &mut ids, &input.path),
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
        (paths, dirs, inputs)
    }

    fn is_quiet(root: &Path, output: &BulkOutput) -> bool {
        let (paths, dirs, inputs) = to_records(output);
        let string = |id: u32| paths[id as usize].as_str();
        quiet(root, &dirs, &inputs, &string)
    }

    #[cfg(feature = "alloc-stats")]
    #[test]
    fn quiet_allocation_budget() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-alloc")?;
        dir.write(".gitignore", "ignored.log\n")?;
        for index in 0..12 {
            dir.write(&format!("sub{index}/f.txt"), "x")?;
        }
        let output = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        let (paths, dirs, inputs) = to_records(&output);
        let string = |id: u32| paths[id as usize].as_str();
        assert!(quiet(dir.path(), &dirs, &inputs, &string));
        let before = crate::infra::alloc_stats::allocations();
        assert!(quiet(dir.path(), &dirs, &inputs, &string));
        let allocs = crate::infra::alloc_stats::allocations() - before;
        eprintln!("probe quiet allocs={allocs}");
        assert!(allocs < 100, "warm quiet check allocated {allocs}");
        let root_path =
            CString::new(dir.path().as_os_str().as_bytes()).map_err(io::Error::other)?;
        let root_fd = unsafe {
            libc::open(
                root_path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        assert!(root_fd >= 0);
        let before = crate::infra::alloc_stats::allocations();
        assert!(chunk_matches(root_fd, &dirs, &string));
        eprintln!(
            "probe chunk allocs={}",
            crate::infra::alloc_stats::allocations() - before
        );
        let before = crate::infra::alloc_stats::allocations();
        let home = std::env::var_os("HOME");
        let home_path = home.as_deref().map(Path::new);
        assert!(
            inputs
                .iter()
                .all(|record| rule_matches(record, &string, home_path))
        );
        eprintln!(
            "probe rules allocs={}",
            crate::infra::alloc_stats::allocations() - before
        );
        let before = crate::infra::alloc_stats::allocations();
        let _ = config_candidates();
        eprintln!(
            "probe candidates allocs={}",
            crate::infra::alloc_stats::allocations() - before
        );
        unsafe { libc::close(root_fd) };
        Ok(())
    }

    #[test]
    fn config_candidates_follow_the_resolution_chain() {
        let lookup = |pairs: &'static [(&'static str, &'static str)]| {
            let pairs: Vec<(&'static str, std::ffi::OsString)> = pairs
                .iter()
                .map(|(name, value)| (*name, std::ffi::OsString::from(*value)))
                .collect();
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, v)| v.clone())
            }
        };
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        let home = Some(PathBuf::from("/home2/tester"));
        assert_eq!(
            config_candidates_from(
                lookup(&[
                    ("GIT_CONFIG_GLOBAL", "/cfg/global"),
                    ("XDG_CONFIG_HOME", "/xdg"),
                    ("GIT_CONFIG_SYSTEM", "/cfg/system"),
                ]),
                home.clone(),
            ),
            paths(&[
                "/cfg/global",
                "/home2/tester/.gitconfig",
                "/xdg/git/config",
                "/cfg/system",
                "/xdg/git/ignore",
            ])
        );
        // Empty env values count as unset; the system config falls back to
        // /etc/gitconfig and XDG to $HOME/.config.
        assert_eq!(
            config_candidates_from(
                lookup(&[
                    ("GIT_CONFIG_GLOBAL", ""),
                    ("XDG_CONFIG_HOME", ""),
                    ("GIT_CONFIG_SYSTEM", ""),
                ]),
                home.clone(),
            ),
            paths(&[
                "/home2/tester/.gitconfig",
                "/home2/tester/.config/git/config",
                "/etc/gitconfig",
                "/home2/tester/.config/git/ignore",
            ])
        );
        // Without a home directory only env-derived paths remain.
        assert_eq!(
            config_candidates_from(lookup(&[("XDG_CONFIG_HOME", "/xdg")]), None),
            paths(&["/xdg/git/config", "/etc/gitconfig", "/xdg/git/ignore"])
        );
        assert_eq!(
            config_candidates_from(lookup(&[]), None),
            paths(&["/etc/gitconfig"])
        );
    }

    #[test]
    fn candidate_sets_compare_as_sets() {
        let current = ["/b", "/a"];
        assert!(same_candidates(&["/a", "/b"], &current));
        assert!(same_candidates(&["/a", "/b"], &["/a", "/a", "/b"]));
        assert!(same_candidates(&[], &[]));
        assert!(!same_candidates(&["/a"], &current));
        assert!(!same_candidates(&["/a", "/b", "/c"], &current));
        assert!(!same_candidates(&[], &current));
    }

    #[test]
    fn home_relative_paths_store_without_the_home_prefix() {
        let home = Path::new("/home2/tester");
        assert_eq!(
            home_form(Path::new("/home2/tester/.gitconfig"), Some(home)),
            (".gitconfig".to_owned(), true)
        );
        assert_eq!(
            home_form(Path::new("/home2/tester/.config/git/ignore"), Some(home)),
            (".config/git/ignore".to_owned(), true)
        );
        assert_eq!(
            home_form(Path::new("/etc/gitconfig"), Some(home)),
            ("/etc/gitconfig".to_owned(), false)
        );
        assert_eq!(
            home_form(Path::new("/home2/tester"), Some(home)),
            ("/home2/tester".to_owned(), false)
        );
        assert_eq!(
            home_form(Path::new("/home2/tester/.gitconfig"), None),
            ("/home2/tester/.gitconfig".to_owned(), false)
        );
    }

    #[test]
    fn config_candidates_are_captured() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-candidates")?;
        dir.write("a.txt", "one")?;
        let output = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        let stored: Vec<&str> = output
            .inputs
            .iter()
            .filter(|input| input.config)
            .map(|input| input.path.as_str())
            .collect();
        assert!(!stored.is_empty());
        #[allow(deprecated)]
        let home = std::env::home_dir();
        let current: Vec<String> = config_candidates()
            .iter()
            .map(|path| home_form(path, home.as_deref()).0)
            .collect();
        let current_refs: Vec<&str> = current.iter().map(String::as_str).collect();
        assert!(same_candidates(&stored, &current_refs));
        Ok(())
    }

    #[test]
    fn changed_config_candidate_breaks_quiet() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-config-edit")?;
        dir.write("a.txt", "one")?;
        let output = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        let (paths, dirs, mut inputs) = to_records(&output);
        let string = |id: u32| paths[id as usize].as_str();
        assert!(quiet(dir.path(), &dirs, &inputs, &string));
        // Flip the present bit of a candidate record: whether the file
        // exists or not, the stored state no longer matches the disk.
        let candidate = inputs
            .iter_mut()
            .find(|record| record.flags & 4 != 0)
            .ok_or_else(|| io::Error::other("config candidate record"))?;
        candidate.flags ^= 1;
        assert!(!quiet(dir.path(), &dirs, &inputs, &string));
        Ok(())
    }

    #[test]
    fn special_files_match_on_identity_not_timestamps() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata("/dev/null")?;
        let paths = ["/dev/null"];
        let string = |id: u32| paths[id as usize];
        let record = |inode: u64| RuleInputRecord {
            path: 0,
            flags: 1 | 4,
            pad: [0; 3],
            size: metadata.len(),
            mtime_ns: 1,
            ctime_ns: 2,
            device: metadata.dev(),
            inode,
            hash_lo: 0,
            hash_hi: 0,
        };
        assert!(rule_matches(&record(metadata.ino()), &string, None));
        assert!(!rule_matches(&record(metadata.ino() + 1), &string, None));
        Ok(())
    }

    #[test]
    fn fingerprints_are_stable_and_quiet_when_unchanged() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-stable")?;
        dir.write(".gitignore", "ignored.log\n")?;
        dir.write("a.txt", "one")?;
        dir.write("sub/b.txt", "two")?;
        let first = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        assert!(first.dirs.iter().any(|entry| entry.path.is_empty()));
        assert!(first.dirs.iter().any(|entry| entry.path == "sub"));
        assert!(
            first
                .inputs
                .iter()
                .any(|input| input.path.ends_with(".gitignore") && input.present)
        );
        assert!(is_quiet(dir.path(), &first));
        let second = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        assert_eq!(first.dirs, second.dirs);
        assert!(is_quiet(dir.path(), &second));
        Ok(())
    }

    #[test]
    fn restored_mtime_edit_breaks_quiet() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-mtime")?;
        let path = dir.write("a.txt", "one")?;
        let output = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        assert!(is_quiet(dir.path(), &output));
        let modified = std::fs::metadata(&path)?.modified()?;
        std::fs::write(&path, "two")?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_modified(modified)?;
        assert!(!is_quiet(dir.path(), &output));
        Ok(())
    }

    #[test]
    fn gitignore_and_exclude_edits_break_quiet() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-rules")?;
        dir.write(".gitignore", "a.log\n")?;
        dir.write(".git/info/exclude", "b.log\n")?;
        dir.write("a.txt", "one")?;
        let output = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        assert!(
            output
                .inputs
                .iter()
                .any(|input| input.path.ends_with(".git/info/exclude") && input.present)
        );
        assert!(is_quiet(dir.path(), &output));
        dir.write(".gitignore", "*.log\n")?;
        assert!(!is_quiet(dir.path(), &output));
        let fresh = walk_output(dir.path(), &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        assert!(is_quiet(dir.path(), &fresh));
        dir.write(".git/info/exclude", "*.tmp\n")?;
        assert!(!is_quiet(dir.path(), &fresh));
        Ok(())
    }

    #[test]
    fn parent_gitignore_edit_breaks_quiet() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-parent")?;
        dir.write(".gitignore", "a.log\n")?;
        dir.write("repo/a.txt", "one")?;
        let root = dir.path().join("repo");
        let output = walk_output(&root, &[]).ok_or_else(|| io::Error::other("bulk walk"))?;
        assert!(is_quiet(&root, &output));
        dir.write(".gitignore", "*.log\n")?;
        assert!(!is_quiet(&root, &output));
        Ok(())
    }

    /// Tracked files that a rule hides are watched with all that decides about them.
    #[test]
    fn hidden_tracked_files_break_quiet() -> io::Result<()> {
        let dir = TestDir::new("quiet-tracked")?;
        let root = dir.path();
        dir.write(".gitignore", "out/\n")?;
        dir.write("a.go", "x")?;
        dir.write("out/mid/deep/b.go", "x")?;
        dir.write("out/mid/gone/d.go", "x")?;
        dir.write("out/c.go", "x")?;
        let git = |arguments: &[&str]| -> io::Result<()> {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(arguments)
                .output()?;
            if output.status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("{output:?}")))
            }
        };
        git(&["init", "-q"])?;
        git(&["add", "-f", "a.go", "out/mid"])?;
        std::fs::remove_file(root.join("out/mid/gone/d.go"))?;
        let full = |paths: &[&str]| -> io::Result<BulkOutput> {
            let output = crate::infra::walk::walk_full(root, &[])?;
            let found: Vec<&str> = output
                .files
                .iter()
                .map(|file| file.path.as_str())
                .filter(|path| path.ends_with(".go"))
                .collect();
            assert_eq!(found, paths);
            Ok(BulkOutput {
                files: output.files,
                dirs: output.dirs,
                inputs: output.inputs,
            })
        };
        let mut output = full(&["a.go", "out/mid/deep/b.go"])?;
        assert!(is_quiet(root, &output));
        // The file changes, a build writes a tracked one again, a marker and an own rule appear.
        let steps: [(&str, &str, &[&str]); 4] = [
            ("out/mid/deep/b.go", "other", &["a.go", "out/mid/deep/b.go"]),
            (
                "out/mid/gone/d.go",
                "x",
                &["a.go", "out/mid/deep/b.go", "out/mid/gone/d.go"],
            ),
            (
                "out/mid/gone/CACHEDIR.TAG",
                "x",
                &["a.go", "out/mid/deep/b.go"],
            ),
            ("out/.silphscopeignore", "deep/\n", &["a.go"]),
        ];
        for (path, content, found) in steps {
            dir.write(path, content)?;
            assert!(!is_quiet(root, &output), "{path}");
            output = full(found)?;
            assert!(is_quiet(root, &output), "{path}");
        }
        git(&["add", "-f", "out/c.go"])?;
        assert!(!is_quiet(root, &output));
        full(&["a.go", "out/c.go"])?;
        Ok(())
    }

    #[test]
    fn denied_directory_keeps_no_fingerprint() -> io::Result<()> {
        let dir = TestDir::new("bulk-fp-denied")?;
        dir.write("sub/b.txt", "two")?;
        dir.write("a.txt", "one")?;
        let sub = dir.path().join("sub");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000))?;
        let output = walk_output(dir.path(), &[]);
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755))?;
        let output = output.ok_or_else(|| io::Error::other("bulk walk"))?;
        let record = output
            .dirs
            .iter()
            .find(|entry| entry.path == "sub")
            .ok_or_else(|| io::Error::other("subdirectory fingerprint"))?;
        assert!(!record.valid);
        assert_eq!(record.latest_ns, i64::MAX);
        Ok(())
    }
}
