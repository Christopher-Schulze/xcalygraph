//! Whoever uses a member of a type uses the type: `show TYPE` and `impact TYPE` name them.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

const COLOR: &str = "package app;
enum Color {
  RED, GREEN;
  static Color first() { return RED; }
  static class Mixer { static int mix() { return 1; } }
}
";

const USE: &str = "package app;
class Use {
  boolean red(Object c) { return c == Color.RED; }
  Color typed(Color c) { return Color.GREEN; }
  int nested() { return Color.Mixer.mix(); }
  boolean twice(Object c) { return red(c); }
}
";

fn answer(root: &Path, arguments: &[&str]) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(arguments)
        .arg("-C")
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .map(str::to_owned)
        .collect())
}

#[test]
fn users_of_members_are_users_of_the_type() -> TestResult {
    let root = support::exclusive_dir("type-members")?;
    fs::write(root.join("Color.java"), COLOR)?;
    fs::write(root.join("Use.java"), USE)?;

    let show = answer(&root, &["show", "Color"])?;
    let through: Vec<&str> = show
        .iter()
        .filter_map(|line| line.strip_prefix("<m "))
        .collect();
    // `typed` names the type itself and stands under `<`; `first` is inside the type.
    assert_eq!(through.len(), 2, "{show:#?}");
    assert!(
        through
            .iter()
            .any(|line| line.starts_with("Use.red") && line.ends_with(" RED"))
    );
    assert!(
        through
            .iter()
            .any(|line| line.starts_with("Use.nested") && line.contains(" mix"))
    );
    assert!(show.iter().any(|line| line.starts_with("< Use.typed")));
    assert!(!show.iter().any(|line| line.starts_with('!')), "{show:#?}");

    let impact = answer(&root, &["impact", "Color"])?;
    for user in [
        "< 1 Use.red",
        "< 1 Use.typed",
        "< 1 Use.nested",
        "< 2 Use.twice",
    ] {
        assert!(
            impact.iter().any(|line| line.starts_with(user)),
            "{user}: {impact:#?}"
        );
    }
    assert!(!impact.iter().any(|line| line.contains("Color.first")));
    assert!(!impact.iter().any(|line| line.starts_with('!')));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_type_used_only_by_itself_keeps_the_absence_note() -> TestResult {
    let root = support::exclusive_dir("type-members")?;
    fs::write(root.join("Color.java"), COLOR)?;
    for command in ["show", "impact"] {
        let lines = answer(&root, &[command, "Color"])?;
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("! no indexed incoming edges")),
            "{command}: {lines:#?}"
        );
        assert!(!lines.iter().any(|line| line.starts_with('<')));
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
