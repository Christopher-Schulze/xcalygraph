//! Root and index directory resolution (`docs/documentation.md`, Command line, `-C` and `--index-dir`).

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use super::error::AppError;
use crate::cli::Options;
use crate::infra::former_name;
use crate::infra::store::{self, Store};

/// The root being indexed and its index store.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// Canonical root directory.
    pub root: PathBuf,
    pub store: Store,
    /// Only the managed base participates in automatic maintenance.
    pub default_base: Option<PathBuf>,
}

impl Workspace {
    pub fn resolve(options: &Options) -> Result<Self, AppError> {
        let cwd = env::current_dir().map_err(AppError::io("current directory"))?;
        let root = match &options.root {
            Some(root) => cwd.join(root),
            None => detect_root(&cwd),
        };
        let root = root
            .canonicalize()
            .map_err(AppError::io(format!("root {}", root.display())))?;
        if !root.is_dir() {
            return Err(AppError::Invalid(format!(
                "root {} is not a directory",
                root.display()
            )));
        }
        let (base, managed) = index_base(options.index_dir.as_deref(), &cwd)?;
        let default_base = managed.then(|| base.clone());
        Ok(Self {
            store: Store::new(store::index_dir(&base, &root)),
            root,
            default_base,
        })
    }

    /// Directories inside the root that the walk must skip (the index itself).
    pub fn excluded(&self) -> Vec<PathBuf> {
        let mut excluded = Vec::new();
        if self.store.dir.starts_with(&self.root) {
            excluded.push(self.store.dir.clone());
            if let Some(base) = self.store.dir.parent()
                && base.starts_with(&self.root)
                && base != self.root
            {
                excluded.push(base.to_path_buf());
            }
        }
        if let Some(base) = &self.default_base {
            for path in [
                base.clone(),
                self.root.join(LOCAL_DIR),
                self.root.join(former_name::LOCAL_DIR),
            ] {
                if path.starts_with(&self.root) && path != self.root && !excluded.contains(&path) {
                    excluded.push(path);
                }
            }
        }
        excluded
    }
}

/// Nearest ancestor of `cwd` containing `.git`, else `cwd`.
pub fn detect_root(cwd: &Path) -> PathBuf {
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
        .to_path_buf()
}

/// Former fallback, excluded from scans and eligible for targeted cleanup only.
pub const LOCAL_DIR: &str = ".silphscope";

/// A caller-supplied base is never subject to automatic eviction.
pub fn index_base(flag: Option<&Path>, cwd: &Path) -> Result<(PathBuf, bool), AppError> {
    if let Some(dir) = flag {
        return Ok((absolute(cwd, dir), false));
    }
    if let Some(dir) = env::var_os("SILPHSCOPE_INDEX_DIR").filter(|value| !value.is_empty()) {
        return Ok((absolute(cwd, Path::new(&dir)), false));
    }
    let (parent, _) =
        temp_paths().map_err(AppError::index_io("locate private temporary storage"))?;
    let base = parent.join("silphscope/graphs");
    check_base(&base, false).map_err(AppError::index_io("check private graph storage"))?;
    Ok((base, true))
}

/// Hosts may change TMPDIR on every invocation. Use the account's stable temp directory.
/// A sandbox can explicitly relocate the entire managed tree, including legacy discovery.
fn temp_paths() -> io::Result<(PathBuf, PathBuf)> {
    if let Some(path) = env::var_os("SILPHSCOPE_TEMP_DIR").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err(io::Error::other("SILPHSCOPE_TEMP_DIR must be absolute"));
        }
        let path = path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .zip(path.file_name())
            .map_or_else(|| path.clone(), |(parent, name)| parent.join(name));
        return Ok((path.clone(), path));
    }
    system_temp()
}

#[cfg(target_os = "macos")]
fn system_temp() -> io::Result<(PathBuf, PathBuf)> {
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: the writable buffer has the supplied byte length. confstr includes the NUL.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if len <= 1 || len > buffer.len() {
        return Err(io::Error::other("user temporary directory unavailable"));
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(&buffer[..len - 1])).canonicalize()?;
    Ok((path.clone(), path))
}

#[cfg(not(target_os = "macos"))]
fn system_temp() -> io::Result<(PathBuf, PathBuf)> {
    let temp = PathBuf::from("/tmp").canonicalize()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    Ok((temp.join(format!("user-{uid}")), temp))
}

pub fn legacy_base() -> Option<PathBuf> {
    let (_, temp) = temp_paths().ok()?;
    let user = ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "user".to_owned());
    if user.contains('/') {
        return None;
    }
    let base = temp.join(format!("silphscope-{user}"));
    private_directory(&base).ok().map(|()| base)
}

fn private_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no preconditions.
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("unsafe graph directory {}", path.display()),
        ));
    }
    Ok(())
}

pub fn check_base(base: &Path, create: bool) -> io::Result<()> {
    let app = base
        .parent()
        .ok_or_else(|| io::Error::other("missing graph parent"))?;
    let parent = app
        .parent()
        .ok_or_else(|| io::Error::other("missing temp parent"))?;
    for path in [parent, app, base] {
        match private_directory(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && !create => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => create_private(path)?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn create_private(base: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(base) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => private_directory(base),
        Err(error) => Err(error),
    }
}

fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    let joined = cwd.join(path);
    // Canonicalize the existing part so prefix checks against the canonical root hold.
    let mut existing = joined.as_path();
    let mut rest = Vec::new();
    while !existing.exists() {
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return joined;
        };
        rest.push(name.to_os_string());
        existing = parent;
    }
    let mut base = existing
        .canonicalize()
        .unwrap_or_else(|_| existing.to_path_buf());
    for name in rest.into_iter().rev() {
        base.push(name);
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::testdir::TestDir;

    #[test]
    fn root_is_nearest_git_ancestor() -> std::io::Result<()> {
        let dir = TestDir::new("workspace")?;
        dir.write("repo/.git/HEAD", "ref")?;
        dir.write("repo/src/deep/x.go", "")?;
        let deep = dir.path().join("repo/src/deep");
        assert_eq!(detect_root(&deep), dir.path().join("repo"));
        let plain = dir.path().join("repo2");
        std::fs::create_dir_all(&plain)?;
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
        let expected = if plain.starts_with(checkout) && checkout.join(".git").exists() {
            checkout
        } else {
            plain.as_path()
        };
        assert_eq!(detect_root(&plain), expected);
        Ok(())
    }

    #[test]
    fn index_inside_root_is_excluded() -> std::io::Result<()> {
        let dir = TestDir::new("workspace-excluded")?;
        let root = dir.path().to_path_buf();
        let workspace = Workspace {
            store: Store::new(store::index_dir(&root.join(".cache/index"), &root)),
            root: root.clone(),
            default_base: None,
        };
        assert_eq!(
            workspace.excluded(),
            [workspace.store.dir.clone(), root.join(".cache/index")]
        );
        let outside = Workspace {
            store: Store::new(PathBuf::from("/elsewhere/x")),
            root,
            default_base: None,
        };
        assert!(outside.excluded().is_empty());
        Ok(())
    }

    #[test]
    fn flag_wins_and_relative_paths_are_absolute() -> std::io::Result<()> {
        let dir = TestDir::new("workspace-base")?;
        let (base, managed) =
            index_base(Some(Path::new("idx/new")), dir.path()).map_err(io::Error::other)?;
        assert!(!managed);
        assert_eq!(base, dir.path().join("idx/new"));
        Ok(())
    }

    #[test]
    fn managed_and_retired_locations_are_excluded_from_scans() -> std::io::Result<()> {
        let dir = TestDir::new("workspace-default-excluded")?;
        let root = dir.path().to_path_buf();
        let base = root.join("tmp/shared");
        let shared = Workspace {
            store: Store::new(store::index_dir(&base, &root)),
            root: root.clone(),
            default_base: Some(base.clone()),
        };
        assert!(shared.excluded().contains(&base));
        for local in [LOCAL_DIR, former_name::LOCAL_DIR] {
            assert!(shared.excluded().contains(&root.join(local)));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn new_base_is_private_and_existing_permissions_are_preserved() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDir::new("workspace-private-base")?;
        let base = dir.path().join("base");
        create_private(&base)?;
        assert_eq!(std::fs::metadata(&base)?.permissions().mode() & 0o077, 0);
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o750))?;
        assert!(create_private(&base).is_err());
        assert_eq!(
            std::fs::metadata(&base)?.permissions().mode() & 0o777,
            0o750
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn colliding_probe_file_is_never_replaced_or_removed() -> std::io::Result<()> {
        use std::os::unix::fs::MetadataExt;

        let dir = TestDir::new("workspace-probe-file")?;
        let base = dir.path().join("base");
        create_private(&base)?;
        let probe = base.join(format!(".probe.{}", std::process::id()));
        std::fs::write(&probe, b"preserve")?;
        let before = std::fs::metadata(&probe)?;
        create_private(&base)?;
        let after = std::fs::metadata(&probe)?;
        assert_eq!(std::fs::read(&probe)?, b"preserve");
        assert_eq!(
            (after.ino(), after.modified()?),
            (before.ino(), before.modified()?)
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn colliding_probe_symlink_and_target_are_never_changed() -> std::io::Result<()> {
        use std::os::unix::fs::{MetadataExt, symlink};

        let dir = TestDir::new("workspace-probe-link")?;
        let base = dir.path().join("base");
        create_private(&base)?;
        let target = dir.path().join("target");
        std::fs::write(&target, b"preserve")?;
        let probe = base.join(format!(".probe.{}", std::process::id()));
        symlink(&target, &probe)?;
        let before_link = std::fs::symlink_metadata(&probe)?;
        let before_target = std::fs::metadata(&target)?;
        create_private(&base)?;
        let after_link = std::fs::symlink_metadata(&probe)?;
        let after_target = std::fs::metadata(&target)?;
        assert!(after_link.file_type().is_symlink());
        assert_eq!(after_link.ino(), before_link.ino());
        assert_eq!(std::fs::read(&target)?, b"preserve");
        assert_eq!(after_target.modified()?, before_target.modified()?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn existing_file_at_index_base_is_not_replaced() -> std::io::Result<()> {
        let dir = TestDir::new("workspace-base-file")?;
        let base = dir.path().join("base");
        std::fs::write(&base, b"preserve")?;
        assert!(create_private(&base).is_err());
        assert_eq!(std::fs::read(&base)?, b"preserve");
        Ok(())
    }

    #[test]
    fn concurrent_base_creation_does_not_interfere() -> std::io::Result<()> {
        let dir = TestDir::new("workspace-probe-concurrent")?;
        let base = dir.path().join("base");
        let barrier = std::sync::Barrier::new(32);
        std::thread::scope(|scope| {
            let handles = (0..32)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        create_private(&base)
                    })
                })
                .collect::<Vec<_>>();
            for handle in handles {
                handle
                    .join()
                    .map_err(|_| std::io::Error::other("base creation thread panicked"))??;
            }
            Ok::<(), std::io::Error>(())
        })?;
        assert_eq!(std::fs::read_dir(&base)?.count(), 0);
        Ok(())
    }

    #[test]
    fn exhausted_probe_names_leave_all_existing_files_untouched() -> std::io::Result<()> {
        let dir = TestDir::new("workspace-probe-exhausted")?;
        let base = dir.path().join("base");
        create_private(&base)?;
        for attempt in 0..128 {
            let name = if attempt == 0 {
                format!(".probe.{}", std::process::id())
            } else {
                format!(".probe.{}.{attempt}", std::process::id())
            };
            std::fs::write(base.join(name), b"preserve")?;
        }
        create_private(&base)?;
        for entry in std::fs::read_dir(&base)? {
            assert_eq!(std::fs::read(entry?.path())?, b"preserve");
        }
        assert_eq!(std::fs::read_dir(&base)?.count(), 128);
        Ok(())
    }
}
