//! Which passage of a document applies: sections with equal titles, numbered anchors, links inside
//! a page and the sections that name a symbol.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

type TestResult = Result<(), Box<dyn Error>>;

const SPEC: &str = "# Retry policy

## Version 2

### Limits

A request is retried at most 5 times by `retry_request`.
See [the wait](#backoff-1).

## Version 1 (obsolete)

### Limits

A request is retried at most 3 times.

### Backoff

Wait one second. Replaced by [Version 2](#version-2).

### Jitter

None.

### Backoff

Never used.
";

const GUIDE: &str = "# Guide

Current: [limits](spec.md#limits). Old: [limits](spec.md#limits-1).
Broken: [gone](spec.md#limits-2).
";

const CLIENT: &str = "def retry_request(send):\n    return send()\n";

fn query(root: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), root)
        .args(args)
        .arg("-C")
        .arg(root)
        .output()?;
    if !output.status.success() {
        return Err(format!("{output:?}").into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn project() -> Result<std::path::PathBuf, Box<dyn Error>> {
    let root = support::exclusive_dir("document-sections")?;
    fs::write(root.join("spec.md"), SPEC)?;
    fs::write(root.join("guide.md"), GUIDE)?;
    fs::write(root.join("client.py"), CLIENT)?;
    Ok(root)
}

#[test]
fn equal_titles_name_the_version_they_belong_to() -> TestResult {
    let root = project()?;
    for flags in [&[][..], &["--json"][..]] {
        let mut args = vec!["find", "how many times is a request retried"];
        args.extend(flags);
        let found = query(&root, &args)?;
        let json = !flags.is_empty();
        for section in ["Version 1 (obsolete)", "Version 2"] {
            let inline = format!("Limits in {section}");
            let field = format!("\"section\":\"{section}\"");
            assert!(
                found.contains(&inline) || json && found.contains(&field),
                "{found}"
            );
        }
    }
    // A single title below an obsolete part says so as well, other single titles stay short.
    let found = query(&root, &["find", "jitter"])?;
    assert!(
        found.contains("heading Jitter in Version 1 (obsolete)"),
        "{found}"
    );
    let found = query(&root, &["find", "retry policy"])?;
    assert!(
        found.contains("Retry policy") && !found.contains("Retry policy in"),
        "{found}"
    );
    let card = query(&root, &["show", "spec.md:14"])?;
    assert!(
        card.starts_with("spec.md:12-15 heading Limits\nin Retry policy > Version 1 (obsolete)\n"),
        "{card}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn numbered_anchors_reach_the_repeated_heading() -> TestResult {
    let root = project()?;
    let current = query(&root, &["show", "spec.md:5", "--exact"])?;
    assert!(
        current.contains("< Guide guide.md:3 references")
            && current.contains("> Backoff in Version 1 (obsolete) spec.md:24 references"),
        "{current}"
    );
    let old = query(&root, &["show", "spec.md:12", "--exact"])?;
    assert!(old.contains("< Guide guide.md:3 references"), "{old}");
    let stale = query(&root, &["audit", "--all"])?;
    assert!(
        stale.contains("spec.md#limits-2") && !stale.contains("limits-1"),
        "{stale}"
    );
    // A heading that is itself called `Limits 1` takes the name, the repeated one moves on.
    let renamed = SPEC.replace("### Jitter", "### Limits 1");
    fs::write(
        root.join("spec.md"),
        renamed.replacen("# Retry policy\n", "# Limits 1\n", 1),
    )?;
    let moved = query(&root, &["show", "spec.md:1", "--exact"])?;
    assert!(moved.contains("< Guide guide.md:3 references"), "{moved}");
    let stale = query(&root, &["audit", "--all"])?;
    assert!(!stale.contains("limits-2"), "{stale}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_symbol_shows_the_section_that_names_it() -> TestResult {
    let root = project()?;
    let card = query(&root, &["show", "retry_request"])?;
    assert!(
        card.contains("< Limits in Version 2 spec.md:7 mentions?") && !card.contains("omitted"),
        "{card}"
    );
    let exact = query(&root, &["show", "retry_request", "--exact"])?;
    assert!(!exact.contains("spec.md:7"), "{exact}");
    // Without the backticks the words are prose.
    fs::write(root.join("spec.md"), SPEC.replace('`', ""))?;
    let card = query(&root, &["show", "retry_request"])?;
    assert!(!card.contains("spec.md"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_document_card_is_its_outline_and_counts_links_into_sections() -> TestResult {
    let root = project()?;
    let card = query(&root, &["show", "spec.md"])?;
    let headings = card
        .lines()
        .filter(|line| line.contains(" heading "))
        .count();
    assert!(
        headings == 8
            && card.contains("  12 heading Limits\n")
            && card.contains("<m Guide guide.md:3 Limits"),
        "{card}"
    );
    let part = query(&root, &["show", "spec.md:10"])?;
    assert!(
        part.contains("m Jitter :20") && !part.contains("m Limits spec.md:5"),
        "{part}"
    );
    // Too many sections for one level: the levels above stay complete.
    let mut long = SPEC.to_owned();
    for i in 0..40 {
        long.push_str(&format!("\n### Step {i}\n\ntext\n"));
    }
    fs::write(root.join("spec.md"), long)?;
    let card = query(&root, &["show", "spec.md"])?;
    assert!(
        card.contains("heading Version 2") && !card.contains("Step"),
        "{card}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
