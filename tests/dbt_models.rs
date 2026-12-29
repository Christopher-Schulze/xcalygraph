//! Models of dbt answer by their name (`src/extract/dbt.rs`).

use crate::support;
use std::error::Error;
use std::fs;
use std::path::Path;

fn ask(root: &Path, args: &[&str]) -> Result<(Option<i32>, String), Box<dyn Error>> {
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), root)
        .args(args)
        .arg("-C")
        .arg(root)
        .output()?;
    Ok((output.status.code(), String::from_utf8(output.stdout)?))
}

#[test]
fn a_model_shows_what_stands_on_it() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("dbt-models")?;
    fs::create_dir_all(root.join("models"))?;
    for (path, text) in [
        ("dbt_project.yml", "name: shop\n"),
        ("models/raw_rows.sql", "select 1 as id\n"),
        ("models/rows.sql", "select * from {{ ref('raw_rows') }}\n"),
        (
            "models/totals.sql",
            "with rows as (select * from {{ ref('rows') }})\nselect count(*) from rows\n",
        ),
        ("models/other.sql", "select * from {{ ref('raw_rows') }}\n"),
    ] {
        fs::write(root.join(path), text)?;
    }
    let (code, impact) = ask(&root, &["impact", "raw_rows"])?;
    assert_eq!(code, Some(0), "{impact}");
    assert!(impact.contains("< 1 rows models/rows.sql:1"), "{impact}");
    assert!(
        impact.contains("< 2 totals models/totals.sql:1"),
        "{impact}"
    );
    let (code, path) = ask(&root, &["path", "totals", "raw_rows"])?;
    assert_eq!(code, Some(0), "{path}");
    assert_eq!(path.lines().count(), 3, "{path}");
    // Two readers of one table have nothing to do with each other.
    let (code, _) = ask(&root, &["path", "other", "totals"])?;
    assert_eq!(code, Some(4));
    fs::remove_dir_all(root)?;
    Ok(())
}
