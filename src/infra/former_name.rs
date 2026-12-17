//! Transition from the former name `xcalygraph` (releases up to 0.2.0): what still answers to
//! it and which installed parts `install` removes. Nothing else in the product knows the name.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &str = "xcalygraph";
/// Candidate that 0.2.0 writes beside itself and asks for its version before the replacement.
const UPDATE_CANDIDATE: &str = ".xcalygraph.update.";
/// Fallback index directory of the former name: never read, never walked.
pub const LOCAL_DIR: &str = ".xcalygraph";
/// Still honored, so no excluded file enters an index unnoticed.
pub const IGNORE_FILE: &str = ".xcalygraphignore";

/// Whether `exe` was started under the former name.
pub fn names(exe: &Path) -> bool {
    exe.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == NAME || name.starts_with(UPDATE_CANDIDATE))
}

/// The name `exe` reports as its first word of `version`; the updater of 0.2.0 expects its own.
pub fn reported(exe: &Path) -> &'static str {
    if names(exe) {
        NAME
    } else {
        env!("CARGO_PKG_NAME")
    }
}

/// First output line of `binary version`, if it runs.
pub fn version_line(binary: &Path) -> Option<String> {
    let output = Command::new(binary).arg("version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    output
        .status
        .success()
        .then(|| text.lines().next().unwrap_or_default().to_owned())
}

fn binary(bin_dir: &Path) -> PathBuf {
    bin_dir.join(NAME)
}

fn skill(home: &Path) -> PathBuf {
    home.join(".agents").join("skills").join(NAME)
}

fn link(home: &Path) -> PathBuf {
    home.join(".claude").join("skills").join(NAME)
}

/// Whether anything of the former name is installed.
pub fn installed(home: &Path, bin_dir: &Path) -> bool {
    [binary(bin_dir), skill(home), link(home)]
        .iter()
        .any(|path| fs::symlink_metadata(path).is_ok())
}

/// Removes the Claude Code link, skill and binary of the former name, each only when proven
/// ours; one line per part. `running` is the executing binary.
pub fn remove(home: &Path, bin_dir: &Path, running: &Path) -> String {
    let (binary, skill, link) = (binary(bin_dir), skill(home), link(home));
    let mut out = String::new();
    let mut part = |path: &Path, ours: bool, remove: &dyn Fn() -> io::Result<()>| {
        if fs::symlink_metadata(path).is_err() {
            return;
        }
        out.push_str(&if !ours {
            format!(
                "! {} kept: not only from SilphScope; check and remove it yourself\n",
                path.display()
            )
        } else if let Err(error) = remove() {
            format!("! {} kept: {error}\n", path.display())
        } else {
            format!("removed {}\n", path.display())
        });
    };
    part(
        &link,
        fs::read_link(&link).is_ok_and(|target| target == skill),
        &|| fs::remove_file(&link),
    );
    part(&skill, is_skill(&skill), &|| {
        for file in SKILL_FILES {
            match fs::remove_file(skill.join(file)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        fs::remove_dir(&skill)
    });
    part(&binary, is_binary(&binary, running), &|| {
        fs::remove_file(&binary)
    });
    out
}

const SKILL_FILES: [&str; 2] = ["SKILL.md", ".version"];

/// A real directory with nothing but the files every release wrote there.
fn is_skill(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
        && fs::read_dir(dir).is_ok_and(|mut entries| {
            entries.all(|entry| {
                entry.is_ok_and(|entry| {
                    entry.file_type().is_ok_and(|kind| kind.is_file())
                        && SKILL_FILES.iter().any(|file| entry.file_name() == *file)
                })
            })
        })
}

fn is_binary(path: &Path, running: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        && (path.canonicalize().is_ok_and(|path| path == running)
            || version_line(path).is_some_and(|line| {
                line.strip_prefix(NAME)
                    .is_some_and(|rest| rest.starts_with(' '))
            }))
}
