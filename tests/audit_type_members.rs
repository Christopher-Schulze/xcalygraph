//! An exported type is used when another file uses one of its members.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::PathBuf;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn exported_type_audit_follows_members_without_hiding_local_only_exports()
-> Result<(), Box<dyn Error>> {
    for extension in ["ts", "js"] {
        let fixture = Fixture(support::exclusive_dir("audit-type-members")?);
        let root = fixture.0.join("repo");
        fs::create_dir(&root)?;
        fs::write(
            root.join(format!("model.{extension}")),
            "export class Used { static create() { return 1; } }\n\
             export class LocalOnly { static create() { return 2; } }\n\
             export class RecursiveOnly { static create() { return RecursiveOnly.create(); } }\n\
             export class Unused { static create() { return 3; } }\n\
             export function localUse() { return LocalOnly.create(); }\n",
        )?;
        fs::write(
            root.join(format!("consumer.{extension}")),
            "import { Used } from './model.js';\n\
             export function request() { return Used.create(); }\n\
             class Other { static create() { return 4; } }\n\
             export function unrelated() { return Other.create(); }\n",
        )?;
        for flags in [vec![], vec!["--exact", "--no-tests", "-k", "class"]] {
            let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
                .args(["audit", "--json", "-p", &format!("model.{extension}")])
                .args(&flags)
                .arg("-C")
                .arg(&root)
                .arg("--index-dir")
                .arg(fixture.0.join("index"))
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = String::from_utf8(output.stdout)?;
            for (name, section) in [
                ("Used", None),
                ("LocalOnly", Some("own-file")),
                ("RecursiveOnly", Some("unused")),
                ("Unused", Some("unused")),
            ] {
                let found = ["dead", "unused", "own-file"].into_iter().find(|section| {
                    text.lines().any(|line| {
                        line.contains(&format!("\"rel\":\"{section}\""))
                            && line.contains(&format!("\"name\":\"model.{name}\""))
                    })
                });
                assert_eq!(found, section, "{extension} {flags:?} {name}: {text}");
            }
        }
    }
    Ok(())
}

/// Private code that only itself uses is dead: a type in its own methods, a recursive function.
#[test]
fn audit_reports_types_and_functions_that_only_use_themselves() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("audit-self-use")?);
    let root = fixture.0.join("repo");
    for (path, content) in [
        ("go.mod", "module example.com/app\n\ngo 1.23\n"),
        (
            "app/app.go",
            r#"package app

type idle struct{ next *idle }

func (i *idle) copy() *idle { return &idle{next: i} }

type node struct{ next *node }

func (n *node) last() *node { return n }

func descend(n int) int {
	if n == 0 {
		return 0
	}
	return descend(n - 1)
}

func Run() *node { return (&node{}).last() }
"#,
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
        (
            "src/lib.rs",
            r#"struct Idle(Option<Box<Idle>>);

impl Idle {
    fn copy(self) -> Idle {
        Idle(None)
    }
}

struct Node(u8);

impl Node {
    fn new() -> Node {
        Node(1)
    }
}

fn descend(n: u8) -> u8 {
    if n == 0 { 0 } else { descend(n - 1) }
}

pub fn run() -> u8 {
    Node::new().0
}
"#,
        ),
    ] {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }
    let run = |args: &[&str]| -> Result<String, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(args)
            .arg("-C")
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let audit = run(&["audit"])?;
    let dead: Vec<&str> = audit
        .lines()
        .skip_while(|line| *line != "dead")
        .skip(1)
        .take_while(|line| *line != "unused")
        .filter_map(|line| line.split(' ').next())
        .collect();
    assert_eq!(
        dead,
        [
            "app.idle",
            "app.idle.copy",
            "app.descend",
            "p::Idle",
            "p::Idle::copy",
            "p::descend"
        ],
        "{audit}"
    );
    // A living type shows its users outside, not its own methods.
    let node = run(&["show", "app.node"])?;
    let users: Vec<&str> = node.lines().filter(|line| line.starts_with("< ")).collect();
    assert_eq!(users, ["< Run app/app.go:18 uses"], "{node}");
    Ok(())
}
