//! Overloads of one method are one NAME for `show` and `impact`.

use crate::support;
use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

fn ask(root: &Path, args: &[&str]) -> Result<(Option<i32>, String), Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(args)
        .arg("-C")
        .arg(root)
        .output()?;
    Ok((output.status.code(), String::from_utf8(output.stdout)?))
}

#[test]
fn overloads_of_one_class_share_a_card() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("overload-cards")?;
    fs::write(
        root.join("Store.cs"),
        "using System;\nnamespace Shop;\npublic class Row {}\npublic class Store {\n  /// <summary>Writes a name. More.</summary>\n  [Obsolete(\"Use the row\")]\n  public void Write(string name) {}\n#if NET8_0\n  public void Write(Row row) { Check(row); }\n#endif\n  public void Write(Row row, int count) { Check(row); }\n  void Check(Row row) {}\n  public void Alone() {}\n}\npublic class Other {\n  public void Write(string name) {}\n}\npublic class Use {\n  void Text(Store s) { s.Write(\"a\"); }\n  void Rows(Store s, Row r) { s.Write(r); s.Write(r, 2); }\n}\n",
    )?;
    let (code, card) = ask(&root, &["show", "Store.Write"])?;
    assert_eq!(code, Some(0), "{card}");
    let lines: Vec<&str> = card.lines().collect();
    assert_eq!(
        lines,
        [
            "Store.Write: 3 overloads",
            "m public void Write(string name) Store.cs:6",
            "m public void Write(Row row) :9",
            "m public void Write(Row row, int count) :11",
            "< Use.Text :19 m:6",
            "< Use.Rows :20 m:9",
            "< Use.Rows :20 m:11",
            "> Store.Check :12",
            "> Row :3 uses",
        ],
        "{card}"
    );
    let (_, json) = ask(&root, &["show", "Store.Write", "--json"])?;
    assert!(
        json.starts_with("{\"t\":\"overloads\",\"name\":\"Store.Write\",\"count\":3}\n"),
        "{json}"
    );
    assert!(json.contains("\"overload\":11"), "{json}");
    let (code, impact) = ask(&root, &["impact", "Store.Write"])?;
    assert_eq!(code, Some(0), "{impact}");
    assert!(
        impact.starts_with("~ Store.Write Store.cs:6,9,11\n"),
        "{impact}"
    );
    assert!(
        impact.contains("Use.Text") && impact.contains("Use.Rows"),
        "{impact}"
    );
    // One of them alone keeps its own card with the whole signature.
    let (_, one) = ask(&root, &["show", "Store.cs:7"])?;
    assert!(
        one.contains(
            "[Obsolete(\"Use the row\")] public void Write(string name)\n// Writes a name.\n"
        ),
        "{one}"
    );
    // Two classes with a method of the name stay a choice.
    let (code, choice) = ask(&root, &["show", "Write"])?;
    assert_eq!(code, Some(3), "{choice}");
    fs::remove_dir_all(root)?;
    Ok(())
}
