//! Files that Git tracks although an ignore rule hides them: Git keeps following a file that was
//! added before the rule or in spite of it. The walk leaves such files out, so its result is
//! compared once with the paths of `.git/index`, and only the folders that hold a missing one are
//! listed again. Rules of `.silphscopeignore` still hide a file.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fs::FileType;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::walk::{IGNORE_FILES, PRUNED_NAMES, walked_path};
use crate::domain::corpus::Stat;
use crate::domain::hash::FastMap;

/// A regular file in the index; links and submodules have other modes.
const REGULAR: u32 = 0o100_000;

/// What the walk has left out.
#[derive(Default)]
pub(super) struct Hidden {
    /// Sorted by path.
    pub files: Vec<Stat>,
    /// Every folder that was listed: a change in one of them can change the files.
    pub folders: Vec<String>,
}

/// Tracked files below `root` that the rules of Git hide from a walk with these files.
pub(super) fn hidden(root: &Path, excluded: &[PathBuf], files: &[Stat]) -> Hidden {
    let mut search = Search {
        excluded,
        found: Hidden::default(),
    };
    let missing = missing(root, files).unwrap_or_default();
    if !missing.is_empty() {
        // The rules above the root count for what stands below it, never for the root itself.
        let mut above: Vec<&Path> = root.ancestors().skip(1).collect();
        above.reverse();
        let mut rules = above.into_iter().filter_map(own_rules).collect();
        search.visit(root, "", &missing, &mut rules, false);
    }
    search.found
}

/// Tracked regular files of the tree that are not among `files`, both in the order of their bytes.
fn missing(root: &Path, files: &[Stat]) -> Option<Vec<String>> {
    let top = root.ancestors().find(|dir| dir.join(".git").exists())?;
    let inside = root.strip_prefix(top).ok()?.to_str()?;
    let prefix = if inside.is_empty() {
        String::new()
    } else {
        format!("{inside}/")
    };
    let git = top.join(".git");
    let folder = if git.is_dir() {
        git
    } else {
        // `gitdir: ../.git/worktrees/name` of a linked work tree
        let text = std::fs::read_to_string(&git).ok()?;
        top.join(text.strip_prefix("gitdir:")?.trim())
    };
    let bytes = std::fs::read(folder.join("index")).ok()?;
    let read = |object| {
        let (mut missing, mut at) = (Vec::new(), 0);
        entries(&bytes, object, |mode, path| {
            let Some(path) = path.strip_prefix(prefix.as_bytes()) else {
                return;
            };
            if mode & 0o170_000 != REGULAR {
                return;
            }
            loop {
                match files.get(at).map(|file| file.path.as_bytes().cmp(path)) {
                    Some(Ordering::Less) => at += 1,
                    Some(Ordering::Equal) => return,
                    _ => break,
                }
            }
            if let Ok(path) = std::str::from_utf8(path) {
                missing.push(path.to_owned());
            }
        })?;
        // Entries of a merge stand in the index up to three times.
        missing.dedup();
        Some(missing)
    };
    // Repositories with SHA-256 name objects with 32 bytes.
    read(20).or_else(|| read(32))
}

/// The two ignore files of this tool in a folder.
fn own_rules(dir: &Path) -> Option<Gitignore> {
    let mut builder = GitignoreBuilder::new(dir);
    let mut any = false;
    for name in IGNORE_FILES {
        let file = dir.join(name);
        if file.is_file() {
            builder.add(file);
            any = true;
        }
    }
    any.then(|| builder.build().ok()).flatten()
}

struct Search<'a> {
    excluded: &'a [PathBuf],
    found: Hidden,
}

impl Search<'_> {
    /// Looks for paths in a folder by the names that it really lists: a file system that ignores
    /// case or the form of an accent would answer for a file that the walk has already found under
    /// its own name, and a link would lead out of the tree.
    fn visit(
        &mut self,
        dir: &Path,
        relative: &str,
        wanted: &[String],
        rules: &mut Vec<Gitignore>,
        parent_has_go_mod: bool,
    ) {
        let Ok(listing) = std::fs::read_dir(dir) else {
            return;
        };
        let entries: FastMap<OsString, FileType> = listing
            .filter_map(Result::ok)
            .filter_map(|entry| Some((entry.file_name(), entry.file_type().ok()?)))
            .collect();
        self.found.folders.push(relative.to_owned());
        let has = |name: &str| entries.contains_key(OsStr::new(name));
        if !relative.is_empty()
            && (has("CACHEDIR.TAG")
                || has("pyvenv.cfg")
                || dir.file_name() == Some(OsStr::new("vendor"))
                    && parent_has_go_mod
                    && has("modules.txt"))
        {
            return;
        }
        let depth = rules.len();
        if IGNORE_FILES.iter().any(|name| has(name)) {
            rules.extend(own_rules(dir));
        }
        let from = if relative.is_empty() {
            0
        } else {
            relative.len() + 1
        };
        let mut rest = wanted;
        while let Some(first) = rest.first() {
            let name = first[from..].split('/').next().unwrap_or_default();
            let path = &first[..from + name.len()];
            let folder = path.len() < first.len();
            // All paths below one folder stand next to each other.
            let own = if folder {
                rest.partition_point(|other| {
                    other.len() > path.len()
                        && other.starts_with(path)
                        && other.as_bytes()[path.len()] == b'/'
                })
            } else {
                1
            };
            let (these, others) = rest.split_at(own.max(1));
            rest = others;
            let kind = entries.get(OsStr::new(name));
            let full = dir.join(name);
            if !kind.is_some_and(|kind| {
                if folder {
                    kind.is_dir()
                } else {
                    kind.is_file()
                }
            }) || folder && (PRUNED_NAMES.contains(&name) || self.excluded.contains(&full))
                || is_left_out(rules, &full, folder)
            {
                continue;
            }
            if folder {
                self.visit(&full, path, these, rules, has("go.mod"));
            } else {
                self.found.files.extend(walked_path(&full, path.to_owned()));
            }
        }
        rules.truncate(depth);
    }
}

/// Whether the deepest rule for a path hides it.
fn is_left_out(rules: &[Gitignore], full: &Path, folder: bool) -> bool {
    let mut found = rules.iter().rev().map(|rules| rules.matched(full, folder));
    found
        .find(|found| !found.is_none())
        .is_some_and(|found| found.is_ignore())
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Hands every entry on, as mode and path in the order of the file.
fn entries(bytes: &[u8], object: usize, mut entry: impl FnMut(u32, &[u8])) -> Option<()> {
    if bytes.get(..4)? != b"DIRC" {
        return None;
    }
    let version = number(bytes, 4)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let mut at = 12;
    let mut path: Vec<u8> = Vec::new();
    for _ in 0..number(bytes, 8)? {
        let start = at;
        let mode = number(bytes, at + 24)?;
        // Files, links, submodules, folders of a sparse index: read with the wrong length of the
        // object names, the number is another one.
        if !matches!(
            mode,
            0o100_644 | 0o100_755 | 0o120_000 | 0o160_000 | 0o040_000
        ) {
            return None;
        }
        let flags = at + 40 + object;
        let extended = bytes.get(flags)? & 0x40 != 0;
        at = flags + if extended { 4 } else { 2 };
        if version == 4 {
            // The number of bytes to drop from the path before, then the rest of this one.
            let mut byte = *bytes.get(at)?;
            at += 1;
            let mut drop = usize::from(byte & 0x7f);
            while byte & 0x80 != 0 {
                byte = *bytes.get(at)?;
                at += 1;
                drop = (drop + 1).checked_shl(7)? | usize::from(byte & 0x7f);
            }
            path.truncate(path.len().checked_sub(drop)?);
            let length = memchr::memchr(0, bytes.get(at..)?)?;
            path.extend_from_slice(&bytes[at..at + length]);
            at += length + 1;
            entry(mode, &path);
        } else {
            let length = memchr::memchr(0, bytes.get(at..)?)?;
            entry(mode, &bytes[at..at + length]);
            // One to eight zeros fill the entry up.
            at = start + (at + length - start + 8) / 8 * 8;
        }
    }
    // Behind the entries stand extensions and a checksum. A split index keeps entries elsewhere.
    let end = bytes.len().checked_sub(object)?;
    while at + 8 <= end {
        if &bytes[at..at + 4] == b"link" {
            return None;
        }
        at = at.checked_add(8 + number(bytes, at + 4)? as usize)?;
    }
    (at == end).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::testdir::TestDir;
    use crate::infra::walk::walk;
    use std::io;
    use std::process::Command;

    fn git(dir: &Path, arguments: &[&str]) -> io::Result<()> {
        let output = Command::new("git")
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
            ])
            .arg("-C")
            .arg(dir)
            .args(arguments)
            .output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("{arguments:?}: {output:?}")))
        }
    }

    fn sources(root: &Path) -> io::Result<Vec<String>> {
        let files = walk(root, &[root.join("own-index")])?;
        let paths = files.into_iter().map(|file| file.path);
        Ok(paths.filter(|path| path.ends_with(".sol")).collect())
    }

    #[test]
    fn a_tracked_file_behind_an_ignore_rule_is_walked() -> io::Result<()> {
        let dir = TestDir::new("tracked")?;
        let root = dir.path();
        dir.write(".gitignore", "deployments/\n*.gen.sol\nnode_modules/\n")?;
        dir.write(".silphscopeignore", "private/\n")?;
        for path in [
            "A.sol",
            "a/deployments/Setup.sol",
            "a/deployments/deep/Ün.sol",
            "a/deployments/private/Key.sol",
            "a/deployments/gone.sol",
            "b/x.gen.sol",
            "node_modules/m/M.sol",
            "own-index/O.sol",
            "cache/CACHEDIR.TAG",
            "cache/C.sol",
        ] {
            dir.write(path, "x")?;
        }
        git(root, &["init", "-q"])?;
        git(root, &["add", "-f", "."])?;
        dir.write("a/deployments/Untracked.sol", "x")?;
        std::fs::remove_file(root.join("a/deployments/gone.sol"))?;
        let expected = [
            "A.sol",
            "a/deployments/Setup.sol",
            "a/deployments/deep/Ün.sol",
            "b/x.gen.sol",
        ];
        assert_eq!(sources(root)?, expected);
        // The folder of a repository, and the other forms of its index.
        assert_eq!(
            sources(&root.join("a"))?,
            ["deployments/Setup.sol", "deployments/deep/Ün.sol"]
        );
        git(root, &["update-index", "--index-version", "4"])?;
        assert_eq!(sources(root)?, expected);
        git(root, &["commit", "-q", "-m", "x"])?;
        git(root, &["worktree", "add", "-q", "../tracked-linked"])?;
        let linked = root.join("../tracked-linked");
        let found = sources(&linked);
        git(
            root,
            &["worktree", "remove", "--force", "../tracked-linked"],
        )?;
        assert_eq!(
            found?,
            [
                "A.sol",
                "a/deployments/Setup.sol",
                "a/deployments/deep/Ün.sol",
                "a/deployments/gone.sol",
                "b/x.gen.sol",
            ]
        );
        Ok(())
    }

    #[test]
    fn an_index_of_objects_with_32_bytes_and_a_damaged_one() -> io::Result<()> {
        let dir = TestDir::new("tracked-damaged")?;
        let root = dir.path();
        dir.write(".gitignore", "out/\n")?;
        dir.write("out/A.sol", "x")?;
        git(root, &["init", "-q", "--object-format=sha256"])?;
        git(root, &["add", "-f", "."])?;
        assert_eq!(sources(root)?, ["out/A.sol"]);
        let index = root.join(".git/index");
        let whole = std::fs::read(&index)?;
        for length in 0..whole.len() {
            std::fs::write(&index, &whole[..length])?;
            // Without its last bytes the list itself can still be whole.
            let found = sources(root)?;
            assert!(found.is_empty() || found == ["out/A.sol"], "{length}");
        }
        for at in 0..whole.len() {
            let mut bytes = whole.clone();
            bytes[at] ^= 0xff;
            std::fs::write(&index, &bytes)?;
            sources(root)?;
        }
        Ok(())
    }

    /// The own rules hold as in the walk: from the root down, nothing below a hidden folder comes
    /// back, and a rule above the root does not hide the root.
    #[test]
    fn the_own_rules_win_over_git() -> io::Result<()> {
        let dir = TestDir::new("tracked-rules")?;
        let root = dir.path();
        dir.write(".gitignore", "*.gen.sol\n")?;
        dir.write(
            ".silphscopeignore",
            "out/\n!out/Keep.gen.sol\nprivate/\nsub/\n!open.gen.sol\n",
        )?;
        dir.write("private/.silphscopeignore", "!k.gen.sol\n")?;
        dir.write("deep/.silphscopeignore", "*.gen.sol\n!b.gen.sol\n")?;
        for path in [
            "out/Keep.gen.sol",
            "private/k.gen.sol",
            "sub/a.gen.sol",
            "sub/in/b.gen.sol",
            "open.gen.sol",
            "deep/a.gen.sol",
            "deep/b.gen.sol",
        ] {
            dir.write(path, "x")?;
        }
        git(root, &["init", "-q"])?;
        git(root, &["add", "-f", "."])?;
        assert_eq!(sources(root)?, ["deep/b.gen.sol", "open.gen.sol"]);
        assert_eq!(sources(&root.join("sub"))?, ["a.gen.sol", "in/b.gen.sol"]);
        Ok(())
    }

    /// A name that the folder does not list is no file, whatever the file system answers.
    #[test]
    fn a_file_counts_once_and_under_its_own_name() -> io::Result<()> {
        let dir = TestDir::new("tracked-names")?;
        let root = dir.path();
        for path in ["Upper/a.sol", "u\u{308}/b.sol", "link/c.sol", "real/d.sol"] {
            dir.write(path, "x")?;
        }
        git(root, &["init", "-q"])?;
        git(root, &["add", "."])?;
        std::fs::rename(root.join("Upper"), root.join("moved"))?;
        std::fs::rename(root.join("moved"), root.join("upper"))?;
        std::fs::remove_dir_all(root.join("link"))?;
        std::os::unix::fs::symlink(root.join("real"), root.join("link"))?;
        let mut found = sources(root)?;
        found.sort_unstable();
        assert_eq!(found, ["real/d.sol", "upper/a.sol", "u\u{308}/b.sol"]);
        Ok(())
    }
}
