//! `ls` and `clean`: the indexes in the index base, for humans tidying up. Indexes are
//! disposable; deleting one only costs the next query a full build.

mod terminal;

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::error::AppError;
use super::workspace::{self, LOCAL_DIR};
use crate::cli::Options;
use crate::infra::store::container::{Container, FORMAT_VERSION, Kind};
use crate::infra::store::{self, Store};
use crate::infra::{file_access, lock};

/// Formats whose envelope and meta encoding this binary reads for ownership checks.
/// image-only changes keep old formats readable for cleanup.
const CLEANUP_FORMATS: [u32; 4] = [FORMAT_VERSION, 37, 36, 35];

struct Entry {
    dir: PathBuf,
    root: PathBuf,
    bytes: u64,
    state: RootState,
    used: Option<SystemTime>,
}

const SOFT_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

/// Pin one slot until the command exits. A missing read-only slot must stay missing.
pub fn open_slot(
    workspace: &workspace::Workspace,
    mode: super::refresh::Mode,
) -> Result<fs::File, AppError> {
    let dir = &workspace.store.dir;
    let pin = match lock::pin(dir, false) {
        Ok(pin) => pin,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if mode == super::refresh::Mode::ReadOnly {
                return Err(AppError::Stale("index missing"));
            }
            if let Some(base) = &workspace.default_base {
                workspace::check_base(base, true)
                    .map_err(AppError::index_io("create private graph storage"))?;
                adopt_legacy(&workspace.root, dir);
            }
            fs::create_dir_all(dir).map_err(AppError::index_io("create graph directory"))?;
            lock::pin(dir, false).map_err(AppError::index_io("open new graph"))?
        }
        Err(error) => return Err(AppError::index_io("open graph")(error)),
    };
    if fs::symlink_metadata(dir.join("facts")).is_ok_and(|info| !info.is_dir()) {
        return Err(AppError::Invalid(
            "invalid graph facts directory".to_owned(),
        ));
    }
    Ok(pin)
}

/// Move only a verified idle slot. Never copy shards or merge directories.
fn adopt_legacy(root: &Path, destination: &Path) {
    if let Some(base) = workspace::legacy_base() {
        let old = store::index_dir(&base, root);
        if let Ok(_idle) = idle(&old)
            && owned_root(&old).as_deref() == Some(root)
            && matches!(destination.try_exists(), Ok(false))
        {
            let _ = fs::rename(old, destination);
        }
    }
}

fn bases(options: &Options) -> Result<Vec<PathBuf>, AppError> {
    let cwd = env::current_dir().map_err(AppError::io("current directory"))?;
    let (base, managed) = workspace::index_base(options.index_dir.as_deref(), &cwd)?;
    let mut bases = vec![base];
    if managed && let Some(old) = workspace::legacy_base() {
        bases.push(old);
    }
    Ok(bases)
}

fn graph_name(root: &Path) -> String {
    root.file_name().map_or_else(
        || "root".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect()
}

pub fn list(options: &Options) -> Result<String, AppError> {
    use super::query::output::{Value, json_object};

    let bases = bases(options)?;
    let mut entries = Vec::new();
    for base in &bases {
        entries.extend(inventory(base).map_err(AppError::io(format!("read {}", base.display())))?);
    }
    entries.sort_by(|a, b| {
        b.used
            .cmp(&a.used)
            .then(a.root.cmp(&b.root))
            .then(a.dir.cmp(&b.dir))
    });
    if !options.json && terminal::interactive() {
        terminal::browse(&mut entries, &bases[0]).map_err(AppError::io("browse graphs"))?;
        return Ok(String::new());
    }
    if entries.is_empty() && !options.json {
        return Ok(format!("no indexes in {}\n", display_path(&bases[0])));
    }
    let mut out = String::new();
    for entry in &entries {
        let status = entry.state.label();
        let legacy = !entry.dir.starts_with(&bases[0]);
        if options.json {
            out.push_str(&json_object(&[
                ("root", Value::Str(&entry.root.to_string_lossy())),
                ("graph", Value::Str(&graph_name(&entry.root))),
                ("bytes", Value::Int(entry.bytes)),
                ("status", Value::Str(status)),
                (
                    "storage",
                    Value::Str(if legacy { "legacy" } else { "current" }),
                ),
            ]));
        } else {
            out.push_str(&format!(
                "{} {} {}{}{}\n",
                display_path(&entry.root),
                super::progress::byte_count(entry.bytes),
                age(entry.used),
                entry.state.suffix(),
                if legacy { " legacy" } else { "" }
            ));
        }
    }
    if !options.json {
        out.push_str(&format!(
            "{} indexes, {} in {}\n",
            entries.len(),
            super::progress::byte_count(entries.iter().map(|entry| entry.bytes).sum()),
            display_path(&bases[0])
        ));
    }
    Ok(out)
}

enum Removal {
    Deleted(u64),
    Busy,
    Unverified,
    Kept,
}

fn idle(dir: &Path) -> io::Result<(fs::File, Option<fs::File>)> {
    let pin = lock::pin(dir, true)?;
    // Older writers only hold the regular lock file. Never create it during cleanup.
    let writer = match file_access::open_existing_regular(&dir.join("lock"), false) {
        Ok(file) => {
            file.try_lock()?;
            Some(file)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok((pin, writer))
}

/// Every deletion, including an old selection from a terminal, is revalidated under both locks.
fn remove(dir: &Path, expected: Option<&Path>, missing: bool) -> io::Result<Removal> {
    let _idle = match idle(dir) {
        Ok(guard) => guard,
        Err(error) => {
            return Ok(match error.kind() {
                io::ErrorKind::WouldBlock => Removal::Busy,
                io::ErrorKind::NotFound => Removal::Kept,
                _ => Removal::Unverified,
            });
        }
    };
    let Some(root) = owned_root(dir).filter(|root| expected.is_none_or(|want| want == root)) else {
        return Ok(Removal::Unverified);
    };
    if missing && root_state(&root) != RootState::Missing {
        return Ok(Removal::Kept);
    }
    let bytes = size(dir);
    Ok(if Store::new(dir.to_path_buf()).drop_all()? {
        Removal::Deleted(bytes)
    } else {
        Removal::Kept
    })
}

/// Deletes verified indexes, preserving entries whose ownership cannot be established.
pub fn clean(options: &Options, roots: &[String]) -> Result<String, AppError> {
    let bases = bases(options)?;
    let cwd = env::current_dir().map_err(AppError::io("current directory"))?;
    let mut targets = Vec::new();
    if roots.is_empty() {
        for base in &bases {
            let dirs =
                candidates(base).map_err(AppError::io(format!("read {}", base.display())))?;
            targets.extend(dirs.into_iter().map(|dir| (dir, None)));
        }
    } else {
        for root in roots.iter().map(|root| cwd.join(root)) {
            let canonical = root.canonicalize().unwrap_or(root);
            for base in &bases {
                targets.push((store::index_dir(base, &canonical), Some(canonical.clone())));
            }
            let local = canonical.join(LOCAL_DIR);
            match fs::symlink_metadata(&local) {
                Ok(metadata) if metadata.is_dir() => targets.push((
                    store::index_dir(&local, &canonical),
                    Some(canonical.clone()),
                )),
                Ok(_) => targets.push((local, Some(canonical))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(AppError::io(format!("read {}", local.display()))(error)),
            }
        }
    }
    targets.sort();
    targets.dedup();
    let mut summary = super::progress::Cleanup::default();
    for (dir, expected_root) in targets {
        match remove(&dir, expected_root.as_deref(), options.missing)
            .map_err(|error| AppError::Io(format!("delete graph {}", display_path(&dir)), error))?
        {
            Removal::Deleted(bytes) => {
                summary.removed += 1;
                summary.bytes += bytes;
            }
            Removal::Busy => summary.busy += 1,
            Removal::Unverified => summary.unverified += 1,
            Removal::Kept => {}
        }
    }
    Ok(summary.render())
}

/// Only a managed build or renewed use stamp pays for inventory. Active readers and the just-built slot always win.
pub fn maintain(base: &Path, current: &Path, root: &Path) {
    let mut entries = match inventory(base) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    if let Some(old) = workspace::legacy_base()
        && let Ok(previous) = inventory(&old)
    {
        entries.extend(previous);
    }
    reclaim(entries, current, root, SOFT_LIMIT);
}

fn reclaim(mut entries: Vec<Entry>, current: &Path, root: &Path, limit: u64) {
    let mut bytes = 0u64;
    entries.retain(|entry| {
        if entry.dir != current {
            let duplicate = entry.root == root;
            if (duplicate || entry.state == RootState::Missing)
                && matches!(
                    remove(&entry.dir, Some(&entry.root), !duplicate),
                    Ok(Removal::Deleted(..))
                )
            {
                return false;
            }
        }
        bytes = bytes.saturating_add(entry.bytes);
        entry.dir != current && entry.state != RootState::Unavailable
    });
    if bytes <= limit {
        return;
    }
    entries.sort_by(|a, b| a.used.cmp(&b.used).then(a.dir.cmp(&b.dir)));
    for entry in entries {
        if let Ok(Removal::Deleted(removed)) = remove(&entry.dir, Some(&entry.root), false) {
            bytes = bytes.saturating_sub(removed);
            if bytes <= limit {
                break;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RootState {
    Present,
    Missing,
    Unavailable,
}

impl RootState {
    fn label(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Missing => "missing",
            Self::Unavailable => "unavailable",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Present => "",
            Self::Missing => " missing",
            Self::Unavailable => " unavailable",
        }
    }
}

fn root_state(root: &Path) -> RootState {
    match fs::metadata(root) {
        Ok(metadata) if metadata.is_dir() => RootState::Present,
        Ok(_) => RootState::Missing,
        // An unplugged volume is not evidence that the project was deleted.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) && !["/Volumes", "/mnt", "/media", "/run/media"]
                .iter()
                .any(|base| root.starts_with(base)) =>
        {
            RootState::Missing
        }
        Err(_) => RootState::Unavailable,
    }
}

fn candidates(base: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_symlink() {
            candidates.push(path);
        } else if kind.is_dir() {
            match fs::symlink_metadata(path.join("meta")) {
                Ok(_) => candidates.push(path),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(candidates)
}

fn owned_root(dir: &Path) -> Option<PathBuf> {
    let meta = dir.join("meta");
    if !regular_file(&meta) {
        return None;
    }
    let (meta, version) = known_meta(&Store::new(dir.to_path_buf()))?;
    let root = PathBuf::from(meta.root);
    if !root.is_absolute() || dir.parent().map(|base| store::index_dir(base, &root))? != dir {
        return None;
    }
    owned_contents(dir, version).then_some(root)
}

fn known_meta(store: &Store) -> Option<(store::Meta, u32)> {
    CLEANUP_FORMATS.iter().find_map(|&version| {
        store
            .read_meta_version(version)
            .ok()
            .map(|meta| (meta, version))
    })
}

fn owned_contents(dir: &Path, version: u32) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        let path = entry.path();
        let valid = match name {
            "meta" => owned_container(&path, Kind::Meta, version),
            "files" => owned_container(&path, Kind::Files, version),
            "derived" => owned_container(&path, Kind::Image, version),
            "git" => owned_container(&path, Kind::Git, version),
            "lock" | "used" => fs::symlink_metadata(&path).is_ok_and(|metadata| {
                file_access::is_unshared_regular(&metadata) && metadata.len() == 0
            }),
            "facts" => owned_shards(&path, version),
            _ => false,
        };
        if !valid {
            return false;
        }
    }
    true
}

fn owned_shards(dir: &Path, version: u32) -> bool {
    if !fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir()) {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        if (name != store::BASE && store::shard_named(name).is_none())
            || !owned_container(&entry.path(), Kind::Facts, version)
        {
            return false;
        }
    }
    true
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| file_access::is_unshared_regular(&metadata))
}

fn owned_container(path: &Path, kind: Kind, version: u32) -> bool {
    regular_file(path) && Container::open_version(path, kind, version).is_ok()
}

fn inventory(base: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for dir in candidates(base)? {
        if !fs::symlink_metadata(&dir).is_ok_and(|info| info.is_dir())
            || !regular_file(&dir.join("meta"))
        {
            continue;
        }
        let store = Store::new(dir.clone());
        let Some((meta, _)) = known_meta(&store) else {
            continue;
        };
        let root = PathBuf::from(meta.root);
        if root.is_absolute() && store::index_dir(base, &root) == dir {
            entries.push(Entry {
                state: root_state(&root),
                root,
                bytes: size(&dir),
                used: store.last_used(),
                dir,
            });
        }
    }
    Ok(entries)
}

fn size(dir: &Path) -> u64 {
    let Ok(read) = fs::read_dir(dir) else {
        return 0;
    };
    read.filter_map(Result::ok)
        .map(|entry| match fs::symlink_metadata(entry.path()) {
            Ok(meta)
                if meta.is_dir() && entry.file_name() == "facts" && !dir.ends_with("facts") =>
            {
                size(&entry.path())
            }
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

/// `5m ago`, `3h ago`, `2d ago`.
fn age(time: Option<SystemTime>) -> String {
    let Some(seconds) = time
        .and_then(|time| time.elapsed().ok())
        .map(|elapsed| elapsed.as_secs())
    else {
        return "unused".to_owned();
    };
    match seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::testdir::TestDir;

    #[test]
    fn pressure_reclaims_only_the_oldest_idle_graph() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("graphs-pressure")?;
        let base = dir.path().join("indexes");
        let mut slots = Vec::new();
        for (i, name) in ["current", "busy", "old", "new"].into_iter().enumerate() {
            let root = dir.path().join(name);
            fs::create_dir(&root)?;
            let store = Store::new(store::index_dir(&base, &root));
            store.create_dirs()?;
            store.write_meta(&store::Meta {
                extraction_version: 1,
                binary_version: "0.2.0".to_owned(),
                root: root.to_string_lossy().into_owned(),
                write_time_ns: 1,
            })?;
            fs::File::open(store.dir.join("meta"))?.set_modified(
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10_000 + i as u64),
            )?;
            slots.push(store.dir);
        }
        let _reader = lock::pin(&slots[1], false)?;
        let entries = inventory(&base)?;
        let total: u64 = entries.iter().map(|entry| entry.bytes).sum();
        reclaim(entries, &slots[0], &dir.path().join("current"), total - 1);
        assert!(slots[0].is_dir() && slots[1].is_dir() && slots[3].is_dir());
        assert!(!slots[2].exists());
        Ok(())
    }

    /// The folder of a build that ended early names its project, so that `ls` shows and `clean`
    /// removes it.
    #[test]
    fn a_build_that_ended_early_is_listed_and_removed() -> Result<(), Box<dyn std::error::Error>> {
        use crate::app::refresh::{Mode, refresh};

        let dir = TestDir::new("graphs-ended")?;
        let base = dir.path().join("indexes");
        // Gone between the start and the scan.
        let root = dir.path().join("vanished");
        let workspace = workspace::Workspace {
            store: Store::new(store::index_dir(&base, &root)),
            root: root.clone(),
            default_base: None,
        };
        assert!(refresh(&workspace, Mode::Write).is_err());
        let roots: Vec<PathBuf> = inventory(&base)?
            .into_iter()
            .map(|entry| entry.root)
            .collect();
        assert_eq!(roots, [root.as_path()]);
        assert!(refresh(&workspace, Mode::ReadOnly).is_err());
        assert!(matches!(
            remove(&workspace.store.dir, None, true)?,
            Removal::Deleted(_)
        ));
        assert!(!workspace.store.dir.exists());
        Ok(())
    }

    #[test]
    fn ages_read_compactly() {
        assert_eq!(age(None), "unused");
        let now = SystemTime::now();
        assert_eq!(age(Some(now)), "just now");
        let hours = now - std::time::Duration::from_secs(3 * 3600 + 5);
        assert_eq!(age(Some(hours)), "3h ago");
    }

    #[test]
    fn sizes_sum_nested_files() -> std::io::Result<()> {
        let dir = TestDir::new("indexes-size")?;
        dir.write("a/meta", "12345")?;
        dir.write("a/facts/00", "123")?;
        assert_eq!(size(&dir.path().join("a")), 8);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_roots_are_not_missing_or_pruned() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDir::new("indexes-unreadable-root")?;
        let parent = dir.path().join("protected");
        let root = parent.join("repo");
        fs::create_dir_all(&root)?;
        let source = dir.write("protected/repo/main.go", "package main\n")?;
        let base = dir.path().join("indexes");
        let store = Store::new(store::index_dir(&base, &root));
        store.create_dirs()?;
        store.write_meta(&store::Meta {
            extraction_version: 1,
            binary_version: "0.2.0".to_owned(),
            root: root.to_string_lossy().into_owned(),
            write_time_ns: 1,
        })?;
        assert_eq!(owned_root(&store.dir), Some(root));
        let options = Options {
            index_dir: Some(base.clone()),
            missing: true,
            ..Options::default()
        };
        let permissions = fs::metadata(&parent)?.permissions();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o000))?;
        let listing = list(&options);
        reclaim(
            inventory(&base)?,
            Path::new("other"),
            Path::new("other"),
            SOFT_LIMIT,
        );
        let retained_after_prune = store.dir.exists();
        let cleaned = clean(&options, &[]);
        let retained_after_clean = store.dir.exists();
        fs::set_permissions(&parent, permissions)?;
        assert!(
            retained_after_prune,
            "permission errors do not prove root removal"
        );
        assert!(
            retained_after_clean,
            "clean --missing must preserve inaccessible roots"
        );
        assert!(!listing?.contains(" missing\n"));
        assert_eq!(cleaned?, "No cached graphs to remove\n");
        assert_eq!(fs::read_to_string(source)?, "package main\n");
        Ok(())
    }
}
