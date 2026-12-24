//! Markup, stylesheets and documents name classes and files; the relation reaches the rule or
//! file of the same application and nothing else.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

/// The incoming lines of `show`, as `path:line`.
fn users(root: &Path, target: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", target, "--json", "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{target}: {output:?}");
    let text = String::from_utf8(output.stdout)?;
    let field = |line: &str, name: &str| {
        let (_, rest) = line.split_once(&format!("\"{name}\":"))?;
        let end = rest.find([',', '}'])?;
        Some(rest[..end].trim_matches('"').to_owned())
    };
    let mut found: Vec<String> = text
        .lines()
        .filter(|line| line.contains("\"rel\":\"in\""))
        .filter_map(|line| Some(format!("{}:{}", field(line, "path")?, field(line, "line")?)))
        .collect();
    found.sort();
    found.dedup();
    Ok(found)
}

fn write(root: &Path, files: &[(&str, &str)]) -> TestResult {
    for (path, content) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }
    Ok(())
}

#[test]
fn names_in_markup_reach_the_rules_and_files_of_their_application() -> TestResult {
    let root = support::exclusive_dir("web-formats")?;
    let bundle = format!(
        ".hero{{background:url(../images/banner.svg)}}{}",
        ".btn{color:red}".repeat(400)
    );
    write(
        &root,
        &[
            ("shop/Shop.csproj", "<Project></Project>\n"),
            (
                "shop/wwwroot/css/site.scss",
                "@import './colors';\n.hero {\n  &__title { color: red }\n}\n",
            ),
            (
                "shop/wwwroot/css/site.css",
                ".hero { }\n.hero__title { color: red }\n",
            ),
            ("shop/wwwroot/css/_colors.scss", ".red { color: red }\n"),
            ("shop/wwwroot/css/all.min.css", &bundle),
            ("shop/wwwroot/images/banner.svg", "<svg></svg>\n"),
            (
                "shop/Pages/Index.cshtml",
                "@page\n@* <p class=\"hero\"> *@\n<div class=\"hero @(open ? 1 : 2)\">\n  <h1 class=\"hero__title btn\">x</h1>\n  <img src=\"~/images/banner.svg\" />\n</div>\n",
            ),
            // The same names in another application of the repository.
            ("admin/package.json", "{\"name\":\"admin\"}\n"),
            ("admin/src/app.css", ".hero {}\n.wide {}\n"),
            (
                "admin/src/app.tsx",
                "export const App = ({ n }) => <p className={cn('wide', n && \"hero\", `col-${n}`)} />\n",
            ),
            ("admin/src/card.module.css", ".card {}\n.card-title {}\n"),
            (
                "admin/src/card.tsx",
                "import styles from './card.module.css'\nexport const Card = () => <p className={styles.card}>{x}</p>\nexport const Title = () => <b className={styles.cardTitle} />\nexport const Other = (styles2) => <i className={styles2.card} />\n",
            ),
            (
                "docs/index.md",
                "# ![Banner](../shop/wwwroot/images/banner.svg)\n\nSee [rules](../admin/src/app.css).\n",
            ),
        ],
    )?;
    for (target, expected) in [
        (
            "shop/wwwroot/css/site.scss::.hero",
            &["shop/Pages/Index.cshtml:3"][..],
        ),
        (
            "shop/wwwroot/css/site.scss::.hero__title",
            &["shop/Pages/Index.cshtml:4"],
        ),
        // Compiled from the rule above.
        ("shop/wwwroot/css/site.css::.hero", &[]),
        ("admin/src/app.css::.hero", &["admin/src/app.tsx:1"]),
        (".wide", &["admin/src/app.tsx:1"]),
        (".card", &["admin/src/card.tsx:2"]),
        (".card-title", &["admin/src/card.tsx:3"]),
        (
            "shop/wwwroot/css/_colors.scss",
            &["shop/wwwroot/css/site.scss:1"],
        ),
        (
            "shop/wwwroot/images/banner.svg",
            &[
                "docs/index.md:1",
                "shop/Pages/Index.cshtml:5",
                "shop/wwwroot/css/all.min.css:1",
            ],
        ),
    ] {
        assert_eq!(users(&root, target)?, expected, "{target}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
