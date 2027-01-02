use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Creates a new, exclusively owned test directory `<repo>/.cache/<label>-<pid>-<n>`; refuses a
/// symlinked `.cache` and never reuses an existing directory.
pub fn exclusive_dir(label: &str) -> io::Result<PathBuf> {
    let cache = Path::new(env!("CARGO_MANIFEST_DIR")).join(".cache");
    std::fs::create_dir_all(&cache)?;
    if std::fs::symlink_metadata(&cache)?.file_type().is_symlink() {
        return Err(io::Error::other("test cache must not be a symlink"));
    }
    let cache = cache.canonicalize()?;
    loop {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = cache.join(format!("{label}-{}-{sequence}", std::process::id()));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Puts an executable copy of `source` at `target`, for a test that starts it. A separate process
/// writes it: a file this process holds open for writing leaks into a child another test thread
/// forks at that moment, and Linux then refuses to start the program ("Text file busy").
pub fn place_program(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut copy = Command::new("/bin/cp");
    // Keep an independent executable without rewriting every block on APFS.
    if cfg!(target_os = "macos") {
        copy.arg("-c");
    }
    let output = copy.arg(source).arg(target).output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o755))
}

/// Starts a test subprocess inside its fixture, without inherited product or Git overrides.
pub fn command(program: impl AsRef<OsStr>, fixture: &Path) -> Command {
    let mut command = Command::new(program);
    let cargo_target = fixture.join("cargo-target");
    for (name, _) in std::env::vars_os() {
        let name_text = name.to_string_lossy();
        if name_text.starts_with("GIT_")
            || name_text.starts_with("SILPHSCOPE_")
            || matches!(
                name_text.as_ref(),
                "BASH_ENV" | "ENV" | "CDPATH" | "TAR_OPTIONS"
            )
        {
            command.env_remove(name);
        }
    }
    command
        .env("HOME", fixture.join("home"))
        .env("TMPDIR", fixture)
        .env("SILPHSCOPE_TEMP_DIR", fixture.join("managed"))
        .env("XDG_CONFIG_HOME", fixture.join("config"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // Fixtures are tiny and several tests run at once; a worker per core each only adds load.
        .env("RAYON_NUM_THREADS", "1")
        .env("GOMAXPROCS", "1")
        .env("CARGO_BUILD_JOBS", "1")
        .env("RUST_TEST_THREADS", "1")
        .env("CARGO_TARGET_DIR", &cargo_target)
        .env("CARGO_BUILD_BUILD_DIR", cargo_target);
    command
}

/// Full-image comparisons include the macOS bulk walk's time-dependent
/// fingerprint eligibility. Keep both captures in the recent-entry window
/// even if a process stalls. The rule file participates in the listing but
/// excludes only itself, leaving every source file and its timestamps intact.
pub fn pin_fingerprint_window(root: &Path) -> io::Result<()> {
    if cfg!(target_os = "macos") {
        let path = root.join(".silphscopeignore");
        let mut rule = std::fs::File::create_new(path)?;
        rule.write_all(b".silphscopeignore\n")?;
        rule.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))?;
    }
    Ok(())
}
