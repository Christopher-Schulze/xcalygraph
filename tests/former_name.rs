//! Transition from the former name: what the updater of release 0.2.0 triggers, what `install`
//! removes and what it must leave alone (`src/infra/former_name.rs`).

use crate::support;

use std::error::Error;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Output;

type TestResult = Result<(), Box<dyn Error>>;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A home with an installation of the former name.
struct Home {
    dir: PathBuf,
    bin: PathBuf,
    skill: PathBuf,
    link: PathBuf,
}

impl Home {
    fn new() -> io::Result<Self> {
        let dir = support::exclusive_dir("former-name")?;
        let home = Self {
            bin: dir.join("home/.local/bin"),
            skill: dir.join("home/.agents/skills/xcalygraph"),
            link: dir.join("home/.claude/skills/xcalygraph"),
            dir,
        };
        fs::create_dir_all(&home.bin)?;
        fs::create_dir_all(&home.skill)?;
        fs::create_dir_all(home.dir.join("home/.claude/skills"))?;
        fs::write(home.skill.join("SKILL.md"), "---\nname: xcalygraph\n")?;
        fs::write(home.skill.join(".version"), "0.2.0\n")?;
        symlink(&home.skill, &home.link)?;
        Ok(home)
    }

    fn script(&self, name: &str, output: &str) -> io::Result<PathBuf> {
        let path = self.bin.join(name);
        let text = self.dir.join("script-text");
        fs::write(&text, format!("#!/bin/sh\necho '{output}'\n"))?;
        support::place_program(&text, &path)?;
        Ok(path)
    }

    fn run(&self, program: &Path, args: &[&str]) -> io::Result<Output> {
        support::command(program, &self.dir).args(args).output()
    }

    fn assert_new_installation(&self) -> TestResult {
        let version = self.run(&self.bin.join("silphscope"), &["version"])?;
        let version = String::from_utf8(version.stdout)?;
        assert!(
            version.starts_with(&format!("silphscope {VERSION}\n"))
                && version.ends_with(&format!("skill {VERSION}\n")),
            "{version}"
        );
        let skill = self.dir.join("home/.agents/skills/silphscope");
        assert_eq!(
            fs::read(skill.join("SKILL.md"))?,
            include_bytes!("../skills/silphscope/SKILL.md")
        );
        assert_eq!(
            fs::read_link(self.dir.join("home/.claude/skills/silphscope"))?,
            skill
        );
        Ok(())
    }

    fn assert_former_parts_gone(&self) {
        for path in [&self.bin.join("xcalygraph"), &self.skill, &self.link] {
            assert!(fs::symlink_metadata(path).is_err(), "{}", path.display());
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn the_updater_of_the_former_name_ends_with_the_new_command() -> TestResult {
    let home = Home::new()?;
    // Release 0.2.0 asks the candidate beside it for its version, renames it over itself and
    // calls `install --skill-only` on it.
    let candidate = home.bin.join(".xcalygraph.update.4711.0");
    let former = home.bin.join("xcalygraph");
    support::place_program(Path::new(BINARY), &candidate)?;
    let reported = home.run(&candidate, &["version"])?;
    assert!(
        String::from_utf8(reported.stdout)?.starts_with(&format!("xcalygraph {VERSION}\n")),
        "the smoke test of 0.2.0 expects its own name"
    );
    fs::rename(&candidate, &former)?;
    let output = home.run(&former, &["install", "--skill-only"])?;
    let text = String::from_utf8(output.stdout)?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("the command is now silphscope\n"), "{text}");
    home.assert_new_installation()?;
    home.assert_former_parts_gone();
    Ok(())
}

#[test]
fn a_normal_install_replaces_a_release_of_the_former_name() -> TestResult {
    let home = Home::new()?;
    home.script("xcalygraph", "xcalygraph 0.2.0")?;
    let output = home.run(Path::new(BINARY), &["install"])?;
    assert_eq!(output.status.code(), Some(0));
    home.assert_new_installation()?;
    home.assert_former_parts_gone();
    let again = String::from_utf8(home.run(Path::new(BINARY), &["install"])?.stdout)?;
    assert!(!again.contains("the command is now"), "{again}");
    Ok(())
}

#[test]
fn foreign_parts_under_the_former_name_stay() -> TestResult {
    let home = Home::new()?;
    let program = home.script("xcalygraph", "another tool 1.0")?;
    let before = fs::read(&program)?;
    fs::write(home.skill.join("notes.md"), "own notes")?;
    fs::remove_file(&home.link)?;
    let elsewhere = home.dir.join("elsewhere");
    symlink(&elsewhere, &home.link)?;
    let output = home.run(Path::new(BINARY), &["install"])?;
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout)?;
    for path in [&program, &home.skill, &home.link] {
        assert!(
            text.contains(&format!("! {} kept", path.display())),
            "{text}"
        );
    }
    assert!(!text.contains("the command is now"), "{text}");
    home.assert_new_installation()?;
    assert_eq!(fs::read(&program)?, before);
    assert_eq!(fs::read_dir(&home.skill)?.count(), 3);
    assert_eq!(fs::read_link(&home.link)?, elsewhere);
    Ok(())
}

#[test]
fn an_update_keeps_the_former_installation_when_the_new_name_is_taken() -> TestResult {
    let home = Home::new()?;
    let former = home.bin.join("xcalygraph");
    support::place_program(Path::new(BINARY), &former)?;
    let taken = home.script("silphscope", "asset extractor 1.4")?;
    let before = fs::read(&taken)?;
    for args in [&["install", "--skill-only"][..], &["install"]] {
        let output = home.run(&former, args)?;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains("is another program"), "{error}");
        assert_eq!(fs::read(&taken)?, before, "{args:?}");
    }
    let version = String::from_utf8(home.run(&former, &["version"])?.stdout)?;
    assert!(version.starts_with("xcalygraph "), "{version}");
    assert_eq!(fs::read_dir(&home.skill)?.count(), 2);
    assert_eq!(fs::read_link(&home.link)?, home.skill);
    Ok(())
}
