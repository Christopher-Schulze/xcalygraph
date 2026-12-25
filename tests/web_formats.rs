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

/// `find KEY` names the script that reads the key through an import of its file.
#[test]
fn json_keys_name_their_readers() -> TestResult {
    let root = support::exclusive_dir("web-json-reads")?;
    write(
        &root,
        &[
            (
                "src/settings.json",
                "{\n  \"server\": {\n    \"portNumber\": 1,\n    \"hostName\": \"x\",\n    \"unusedKey\": 2\n  },\n  \"retry\": { \"limitCount\": 3 }\n}\n",
            ),
            (
                "src/listen.ts",
                "import config from './settings.json'\n\nexport function listen() { return open(config.server.portNumber) }\n",
            ),
            (
                "src/retry.js",
                "const settings = require('./settings.json')\nconst { retry: { limitCount } } = settings;\nmodule.exports = limitCount\n",
            ),
            (
                "src/other.ts",
                "const config = { server: { hostName: 'y', unusedKey: 1 } }\nexport const host = config.server.hostName\n",
            ),
            (
                "src/view.vue",
                "<script setup>\nimport * as config from './settings.json'\n</script>\n<template><p>{{ config.server.hostName }}</p></template>\n",
            ),
        ],
    )?;
    for (key, expected) in [
        (
            "server.portNumber",
            "<definition src/settings.json:3 <read src/listen.ts:3",
        ),
        (
            "retry.limitCount",
            "<definition src/settings.json:7 <read src/retry.js:2",
        ),
        (
            "server.hostName",
            "<definition src/settings.json:4 <read src/view.vue:4",
        ),
        ("server.unusedKey", "<definition src/settings.json:5 -read"),
    ] {
        let output = support::command(BINARY, &root)
            .args(["find", key, "-C"])
            .arg(&root)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        assert!(text.contains(expected), "{key}: {text}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

fn utf16(text: &str, unit: fn(u16) -> [u8; 2]) -> Vec<u8> {
    "\u{feff}"
        .encode_utf16()
        .chain(text.encode_utf16())
        .flat_map(unit)
        .collect()
}

/// Windows tools write UTF-16: its files answer like the same text in UTF-8, with their lines and
/// their source, also against a revision.
#[test]
fn files_in_utf16_are_read_like_utf8() -> TestResult {
    let root = support::exclusive_dir("utf16-sources")?;
    let git = |arguments: &[&str]| -> TestResult {
        let output = support::command("git", &root)
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
            .args(arguments)
            .current_dir(&root)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(())
    };
    let ask = |arguments: &[&str]| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(arguments)
            .arg("-C")
            .arg(&root)
            .output()?;
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        Ok(String::from_utf8(output.stdout)?)
    };
    let manifest = "@{\r\n  # Größe 𝄞\r\n  RootModule = 'Shop.psm1'\r\n  FunctionsToExport = 'Get-Order'\r\n}\r\n";
    let module = "# Bestellungen\nfunction Get-Order {\n  Get-Hidden\n}\nfunction Get-Hidden {\n  'hidden'\n}\n";
    write(
        &root,
        &[("use.ps1", "Import-Module ./Shop.psd1\nGet-Order\n")],
    )?;
    fs::write(root.join("Shop.psd1"), utf16(manifest, u16::to_le_bytes))?;
    fs::write(root.join("Shop.psm1"), utf16(module, u16::to_be_bytes))?;
    fs::write(
        root.join("LICENSE"),
        utf16("Free to use.\n", u16::to_le_bytes),
    )?;
    git(&["init", "-q"])?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "start"])?;

    // The export list of the manifest names the function, on its own line.
    assert_eq!(users(&root, "Get-Order")?, ["Shop.psd1:4", "use.ps1:2"]);
    assert_eq!(users(&root, "Get-Hidden")?, ["Shop.psm1:3"]);
    let found = ask(&["find", "Get-Hidden"])?;
    assert!(
        found.contains("Shop.psm1\n  5 function Get-Hidden\n    6   'hidden'\n"),
        "{found}"
    );
    let license = ask(&["find", "free use"])?;
    assert!(license.contains("LICENSE"), "{license}");

    let edited = module.replace("'hidden'", "'shown'");
    fs::write(root.join("Shop.psm1"), utf16(&edited, u16::to_be_bytes))?;
    let changed = ask(&["impact", "--diff"])?;
    assert!(changed.contains("Get-Hidden Shop.psm1:5"), "{changed}");
    assert!(!changed.contains("~ fn Get-Order"), "{changed}");
    fs::remove_dir_all(root)?;
    Ok(())
}

fn shown(root: &Path, target: &str) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", target, "--all", "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{target}: {output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

/// Which address, page and script supply a handler, and who sees an injected service.
#[test]
fn razor_pages_reach_their_model_layout_and_handlers() -> TestResult {
    let root = support::exclusive_dir("razor-pages")?;
    write(
        &root,
        &[
            (
                "Shop.csproj",
                "<Project Sdk=\"Microsoft.NET.Sdk.Web\"></Project>\n",
            ),
            (
                "Pages/Orders/Edit.cshtml",
                "@page \"{id}\"\n@model EditModel\n@section Scripts { <p>@Model.Ärger</p> }\n<form method=\"post\"><button asp-page-handler=\"Save\">@Clock.Now()</button></form>\n",
            ),
            (
                "Pages/Orders/Edit.cshtml.cs",
                "namespace Shop.Pages.Orders;\npublic class EditModel : PageModel\n{\n    public string Ärger { get; set; }\n    public void OnPostSave() { }\n}\n",
            ),
            (
                "Other/Edit.cs",
                "namespace Other;\npublic class EditModel\n{\n    public string Ärger { get; set; }\n    public void OnPostSave() { }\n}\n",
            ),
            (
                "Pages/_ViewImports.cshtml",
                "@namespace Shop.Pages\n@inject Shop.Times.Clock Clock\n",
            ),
            ("Pages/_ViewStart.cshtml", "@{ Layout = \"_Layout\"; }\n"),
            (
                "Pages/Shared/_Layout.cshtml",
                "<body>@RenderBody()\n@RenderSection(\"Scripts\", false)</body>\n",
            ),
            (
                "Times.cs",
                "namespace Shop.Times\n{\n    public class Clock\n    {\n        public string Now() => \"\";\n    }\n}\n",
            ),
            (
                "Winter.cs",
                "namespace Shop.Winter\n{\n    public class Clock\n    {\n        public string Now() => \"\";\n    }\n}\n",
            ),
        ],
    )?;
    let page = "Pages/Orders/Edit.cshtml";
    assert_eq!(
        users(&root, "Pages/Orders/Edit.cshtml.cs::OnPostSave")?,
        [format!("{page}:4")]
    );
    assert!(users(&root, "Other/Edit.cs::OnPostSave")?.is_empty());
    assert_eq!(
        users(&root, &format!("{page}::Edit"))?,
        [format!("{page}:1")]
    );
    assert!(shown(&root, &format!("{page}::Edit"))?.contains("page /Orders/Edit/{id}"));
    assert_eq!(
        users(&root, "Pages/Shared/_Layout.cshtml:2")?,
        [format!("{page}:3")]
    );
    assert!(
        shown(&root, "Pages/Orders/Edit.cshtml.cs::EditModel.Ärger")?
            .contains(&format!("{page}:3"))
    );
    assert!(!shown(&root, "Other/Edit.cs::EditModel.Ärger")?.contains(page));
    assert_eq!(users(&root, "Times.cs::Now")?, [format!("{page}:4")]);

    // The service comes from a file that the page does not name.
    write(
        &root,
        &[(
            "Pages/_ViewImports.cshtml",
            "@namespace Shop.Pages\n@inject Shop.Winter.Clock Clock\n",
        )],
    )?;
    assert!(users(&root, "Times.cs::Now")?.is_empty());
    assert_eq!(users(&root, "Winter.cs::Now")?, [format!("{page}:4")]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Names in Razor that look like more than they are.
#[test]
fn razor_names_that_mean_something_else_reach_nothing() -> TestResult {
    let root = support::exclusive_dir("razor-decoys")?;
    write(
        &root,
        &[
            (
                "Shop.csproj",
                "<Project Sdk=\"Microsoft.NET.Sdk.Web\"></Project>\n",
            ),
            (
                "Parts/Card.razor",
                "<p>@Header @Title</p>\n@code {\n  [Parameter] public RenderFragment? Header { get; set; }\n  [Parameter] public string Title { get; set; }\n  [Parameter] public EventCallback OnSave { get; set; }\n}\n",
            ),
            ("Parts/Header.razor", "<h1></h1>\n"),
            (
                "Parts/Use.razor",
                "<Card Title=\"Save\" OnSave=\"Save\"><Header>x</Header></Card>\n<p>@model.Name</p>\n@code {\n  Row model = new();\n  void Save() { }\n}\n",
            ),
            (
                "Row.cs",
                "namespace Shop;\npublic class Row { public string Name { get; set; } }\n",
            ),
            (
                "Controllers/HomeController.cs",
                "namespace Shop;\npublic class HomeController : Controller\n{\n    public IActionResult Index(string kind) => View(\"Other\" + kind);\n    public IActionResult Named() => View(viewName: \"Other\");\n    public IActionResult Renamed() => View($\"Other{1}\");\n}\n",
            ),
            (
                "Areas/Admin/Controllers/HomeController.cs",
                "namespace Shop.Admin;\npublic class HomeController : Controller\n{\n    public void Purge() { }\n    public void Named() { }\n}\n",
            ),
            (
                "Views/Home/Index.cshtml",
                "@{\n  // Layout = \"_Old\";\n  // Html.Partial(\"_Old\")\n}\n<a asp-controller=\"Home\" asp-area=\"\" asp-action=\"Purge\"></a>\n<a asp-controller=\"Home\" asp-area=\"Admin\" asp-action=\"Named\"></a>\n@Html.Shout(\"x\")\n<partial name=\"Card\" />\n",
            ),
            ("Views/Home/Other.cshtml", "<p></p>\n"),
            ("Views/Home/Renamed.cshtml", "<p></p>\n"),
            ("Views/Home/Card.cshtml", "<p></p>\n"),
            ("Views/Shared/_Old.cshtml", "<p></p>\n"),
            ("Views/Shared/_New.cshtml", "<p></p>\n"),
            ("Views/_ViewStart.cshtml", "@{ Layout = \"_New\"; }\n"),
            ("Views/_ViewImports.cshtml", "@using Shop\n"),
            (
                "Help.cs",
                "namespace Shop;\npublic static class Help\n{\n    public static string Shout(this IHtmlHelper html, string text) => text;\n}\n",
            ),
        ],
    )?;
    for (target, expected) in [
        ("Parts/Header.razor::Header", &[][..]),
        ("Parts/Use.razor::Save", &["Parts/Use.razor:1"]),
        (
            "Views/Home/Other.cshtml::Other",
            &["Controllers/HomeController.cs:5"],
        ),
        ("Views/Home/Renamed.cshtml::Renamed", &[]),
        ("Views/Shared/_Old.cshtml::_Old", &[]),
        ("Areas/Admin/Controllers/HomeController.cs::Purge", &[]),
        (
            "Areas/Admin/Controllers/HomeController.cs::Named",
            &["Views/Home/Index.cshtml:6"],
        ),
        ("Help.cs::Shout", &["Views/Home/Index.cshtml:7"]),
    ] {
        assert_eq!(users(&root, target)?, expected, "{target}");
    }
    assert!(shown(&root, "Row.Name")?.contains("r Use Parts/Use.razor:2"));
    let layout = shown(&root, "Views/Shared/_New.cshtml::_New")?;
    assert!(
        layout.contains("Index Views/Home/Index.cshtml:1 references\n"),
        "{layout}"
    );
    assert!(
        layout.contains("Card Views/Home/Card.cshtml:1 references?\n"),
        "{layout}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
