//! Markup, stylesheets and documents name classes and files; the relation reaches the rule or
//! file of the same application and nothing else.

use crate::support;

use std::error::Error;
use std::fs;
use std::io;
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

/// Which controller, route and layout stand behind a view, and who fills a place of the layout.
#[test]
fn blade_views_reach_their_layout_components_and_routes() -> TestResult {
    let root = support::exclusive_dir("blade-views")?;
    let page = "resources/views/orders/show.blade.php";
    write(
        &root,
        &[
            (
                "routes/web.php",
                "<?php\nuse App\\Http\\OrderController;\nRoute::prefix('shop')->name('shop.')->group(function () {\n    Route::get('orders/{order}', [OrderController::class, 'show'])->name('orders.show');\n});\n",
            ),
            (
                "app/Http/OrderController.php",
                "<?php\nnamespace App\\Http;\nuse App\\Models\\Order;\nclass OrderController\n{\n    public function show(Order $order) { return view('orders.show', compact('order')); }\n}\n",
            ),
            (
                "app/Models/Order.php",
                "<?php\nnamespace App\\Models;\nclass Order\n{\n    const OPEN = 1;\n    public function total() { return 1; }\n    public static function newest() { return 1; }\n}\n",
            ),
            (
                "app/Models/Bill.php",
                "<?php\nnamespace App\\Models;\nclass Bill\n{\n    public function total() { return 1; }\n}\n",
            ),
            (
                "app/View/Components/Price.php",
                "<?php\nnamespace App\\View\\Components;\nclass Price extends Component\n{\n    public function render() { return view('components.price'); }\n}\n",
            ),
            ("resources/views/components/price.blade.php", "<b></b>\n"),
            (
                page,
                "{{-- Größe: @include('orders.old') --}}\n@extends('layouts.app')\n@section('main')\n  <x-price :order=\"$order\" />\n  @include('orders.lines')\n  {{ \\App\\Models\\Order::OPEN }} @{{ $order->total() }} me@include.com\n  <a href=\"{{ route('shop.orders.show', $order) }}\">x</a>\n  {{ App\\Models\\Order::newest() }}\n@endsection\n@verbatim @include('orders.old') @endverbatim\n",
            ),
            (
                "resources/views/orders/lines.blade.php",
                "{{ $order->total() }}\n",
            ),
            ("resources/views/orders/old.blade.php", "<p></p>\n"),
            (
                "resources/views/layouts/app.blade.php",
                "<main>\n@yield('main')\n</main>\n",
            ),
            (
                "resources/views/layouts/print.blade.php",
                "<main>\n@yield('main')\n</main>\n",
            ),
        ],
    )?;
    let at = |line: u32| format!("{page}:{line}");
    for (target, expected) in [
        (page, vec!["app/Http/OrderController.php:6".to_owned()]),
        ("resources/views/layouts/app.blade.php:2", vec![at(3)]),
        ("resources/views/layouts/print.blade.php:2", vec![]),
        ("app/View/Components/Price.php::Price", vec![at(4)]),
        ("resources/views/orders/lines.blade.php", vec![at(5)]),
        ("resources/views/orders/old.blade.php", vec![]),
        ("app/Models/Order.php::OPEN", vec![at(6)]),
        ("app/Models/Order.php::newest", vec![at(8)]),
        // The controller hands the order to the page, the page to the partial.
        (
            "app/Models/Order.php::total",
            vec!["resources/views/orders/lines.blade.php:1".to_owned()],
        ),
        ("app/Models/Bill.php::total", vec![]),
        ("route shop.orders.show", vec![at(7)]),
        (
            "app/Http/OrderController.php::show",
            vec!["routes/web.php:4".to_owned()],
        ),
    ] {
        assert_eq!(users(&root, target)?, expected, "{target}");
    }

    // The class of the variable stands in the controller alone.
    write(
        &root,
        &[(
            "app/Http/OrderController.php",
            "<?php\nnamespace App\\Http;\nuse App\\Models\\Bill;\nclass OrderController\n{\n    public function show(Bill $order) { return view('orders.show', compact('order')); }\n}\n",
        )],
    )?;
    assert!(users(&root, "app/Models/Order.php::total")?.is_empty());
    assert_eq!(
        users(&root, "app/Models/Bill.php::total")?,
        ["resources/views/orders/lines.blade.php:1"]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Compares the users of several declarations at once.
fn users_of(root: &Path, targets: &[(&str, &[&str])]) -> TestResult {
    let mut wrong = Vec::new();
    for (target, expected) in targets {
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        let found = users(root, target)?;
        if found != expected {
            wrong.push(format!("{target}: {found:?} instead of {expected:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// Two applications in one tree declare the same names; each view means its own.
#[cfg(feature = "lang-php")]
#[test]
fn blade_names_stay_in_their_application() -> TestResult {
    let root = support::exclusive_dir("blade-applications")?;
    let mut files: Vec<(String, String)> = Vec::new();
    for (app, extra) in [("a", "Blade::component('tag', Alert::class);\n"), ("b", "")] {
        for (path, text) in [
            (
                "app/View/Components/Alert.php",
                "<?php\nnamespace App\\View\\Components;\nclass Alert extends Component {}\n".to_owned(),
            ),
            (
                "app/Livewire/Feed.php",
                "<?php\nnamespace App\\Livewire;\nclass Feed extends Component {}\n".to_owned(),
            ),
            (
                "app/Boot.php",
                format!("<?php\nnamespace App;\nuse App\\View\\Components\\Alert;\nBlade::directive('{app}money', fn () => 1);\n{extra}"),
            ),
            (
                "routes/web.php",
                format!("<?php\nRoute::get('x', [X::class, 'x'])->name('only.{app}');\n"),
            ),
            ("resources/views/components/tag.blade.php", "<b></b>\n".to_owned()),
            (
                "resources/views/page.blade.php",
                "<x-alert />\n<livewire:feed />\n@section('t')\n<x-tag />\n@endsection\n{{ route('only.a') }}\n@amoney(1)\n<b @toggle=\"open\"></b>\n".to_owned(),
            ),
        ] {
            files.push((format!("{app}/{path}"), text));
        }
    }
    files.push(("b/a.css".to_owned(), "@keyframes toggle {}\n".to_owned()));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (&**path, &**text))
        .collect();
    write(&root, &files)?;
    let page = |app: &str, line: u32| format!("{app}/resources/views/page.blade.php:{line}");
    users_of(
        &root,
        &[
            (
                "a/app/View/Components/Alert.php::Alert",
                &["a/app/Boot.php:5", &page("a", 1), &page("a", 4)],
            ),
            ("b/app/View/Components/Alert.php::Alert", &[&page("b", 1)]),
            ("b/app/Livewire/Feed.php::Feed", &[&page("b", 2)]),
            (
                "b/resources/views/components/tag.blade.php",
                &[&page("b", 4)],
            ),
            ("route only.a", &[&page("a", 6)]),
            ("@amoney", &[&page("a", 7)]),
            ("b/a.css::@toggle", &[]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Names of routes with their groups, resources and handlers.
#[cfg(feature = "lang-php")]
#[test]
fn laravel_routes_have_the_names_of_their_groups() -> TestResult {
    let root = support::exclusive_dir("laravel-routes")?;
    write(
        &root,
        &[
            (
                "routes/web.php",
                "<?php\nuse App\\C;\nuse App\\Mid;\nRoute::group(['prefix' => 'x'], function () {\n    Route::group(['as' => 'inner.'], function () { Route::get('a', [C::class, 'show'])->name('a'); });\n});\nRoute::name('sub.')->group(__DIR__.'/sub.php');\nRoute::name('adm.')->get('z', [C::class, 'show'])->name('z');\nRoute::resource('admin/films', C::class)->only(['index']);\nRoute::get('cl', function () { return app(Mid::class)->go(); })->name('closure');\nRoute::middleware(Mid::class)->get('m', [C::class, 'mid'])->name('mid');\nRoute::get('d', [C::class, 'index'])->name('dashboard');\nRoute::controller(C::class)->group(function () { Route::get('g', 'grouped')->name('grouped'); });\n",
            ),
            (
                "routes/sub.php",
                "<?php\nRoute::get('u', [App\\C::class, 'users'])->name('users');\n",
            ),
            (
                "app/C.php",
                "<?php\nnamespace App;\nclass C\n{\n    function index() {}\n    function show($request) { return $request->route('mid'); }\n    function mid() {}\n    function users() {}\n    function grouped() {}\n    function destroy() {}\n}\n",
            ),
            (
                "app/Mid.php",
                "<?php\nnamespace App;\nclass Mid\n{\n    function __invoke() {}\n    function go() {}\n}\n",
            ),
            (
                "resources/views/a.blade.php",
                "{{ route('inner.a') }}\n{{ route('sub.users') }}\n{{ route('users') }}\n{{ route('adm.z') }}\n{{ route('films.index') }}\n{{ route('films.destroy') }}\n{{ route('dashboard.stats') }}\n",
            ),
        ],
    )?;
    let at = |line: u32| format!("resources/views/a.blade.php:{line}");
    users_of(
        &root,
        &[
            ("route inner.a", &[&at(1)]),
            ("routes/sub.php::route users", &[&at(2)]),
            ("route adm.z", &[&at(4)]),
            ("route films", &[&at(5)]),
            ("route dashboard", &[]),
            ("route mid", &[]),
            ("app/Mid.php::__invoke", &[]),
            ("app/C.php::mid", &["routes/web.php:11"]),
            (
                "app/C.php::index",
                &["routes/web.php:9", "routes/web.php:12"],
            ),
            ("app/C.php::grouped", &["routes/web.php:13"]),
            ("app/C.php::destroy", &[]),
            ("app/C.php::users", &["routes/sub.php:2"]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Comments, strings and foreign `@` rules of a template move or hide nothing.
#[cfg(feature = "lang-php")]
#[test]
fn blade_code_keeps_its_lines() -> TestResult {
    let root = support::exclusive_dir("blade-lines")?;
    write(
        &root,
        &[
            (
                "app/O.php",
                "<?php\nnamespace App;\nclass O\n{\n    const K = 1;\n    static function make() {}\n    static function hash() {}\n    static function late() {}\n}\n",
            ),
            (
                "resources/views/a.blade.php",
                "<a x=\"{{ 'http://a' }}\">{{ \\App\\O::make() }}</a>\n@php $q = 1; # don't @endphp {{ \\App\\O::hash() }}\n@include('b', [\n  'a' => 1, // don't\n  'b' => \\App\\O::K,\n])\n@media (min-width: 100px) { }\n@section('a')\n@pushOnce('js', 'k') x @endPushOnce\n<x-slot :name=\"$n\">x</x-slot>\n{{ \\App\\O::late() }}\n@endsection\n@include('orders.' . ($x ? 'b' : 'c'))\n<x-app-layout>\n@push('scripts') x @endpush\n</x-app-layout>\n",
            ),
            ("resources/views/b.blade.php", "<p></p>\n"),
            (
                "resources/views/components/app-layout.blade.php",
                "@stack('scripts')\n",
            ),
        ],
    )?;
    let at = |line: u32| format!("resources/views/a.blade.php:{line}");
    users_of(
        &root,
        &[
            ("app/O.php::make", &[&at(1)]),
            ("app/O.php::hash", &[&at(2)]),
            ("app/O.php::K", &[&at(5)]),
            ("resources/views/b.blade.php", &[&at(3)]),
            (
                "resources/views/components/app-layout.blade.php:1",
                &[&at(15)],
            ),
        ],
    )?;
    let output = support::command(BINARY, &root)
        .args(["show", "resources/views/a.blade.php::a", "-C"])
        .arg(&root)
        .output()?;
    let shown = String::from_utf8(output.stdout)?;
    assert!(shown.contains("a.blade.php:8-12"), "{shown}");
    assert!(shown.contains("late"), "{shown}");
    assert!(!shown.contains("coverage"), "{shown}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A name that is written out means that class at its own place alone.
#[cfg(feature = "lang-php")]
#[test]
fn full_php_names_hold_for_themselves() -> TestResult {
    let root = support::exclusive_dir("php-full-names")?;
    let order = |space: &str| {
        format!(
            "<?php\nnamespace {space};\nclass Order\n{{\n    static function make() {{}}\n    function own() {{}}\n}}\nfunction fmt() {{}}\n"
        )
    };
    write(
        &root,
        &[
            ("app/Http/Order.php", &order("App\\Http")),
            ("app/Other/Order.php", &order("App\\Other")),
            (
                "app/Http/C.php",
                "<?php\nnamespace App\\Http;\nuse App\\Other;\nclass C\n{\n    function e(Order $o) { return $o->own(); }\n    function f(\\App\\Other\\Order $o) { return $o->own(); }\n    function g() { \\App\\Other\\Order::make(); Order::make(); }\n    function h() { \\App\\Other\\fmt(); fmt(); }\n    function i() { Other\\Order::make(); }\n    function j() { return new \\App\\Other\\Order(); }\n}\n",
            ),
        ],
    )?;
    let at = |line: u32| format!("app/Http/C.php:{line}");
    users_of(
        &root,
        &[
            ("app/Http/Order.php::own", &[&at(6)]),
            ("app/Other/Order.php::own", &[&at(7)]),
            ("app/Http/Order.php::make", &[&at(8)]),
            ("app/Other/Order.php::make", &[&at(8), &at(10)]),
            ("app/Http/Order.php::fmt", &[&at(9)]),
            ("app/Other/Order.php::fmt", &[&at(9)]),
            ("app/Http/Order.php::Order", &[&at(6), &at(8)]),
            (
                "app/Other/Order.php::Order",
                &[&at(7), &at(8), &at(10), &at(11)],
            ),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Two Express applications with views of equal names: each render call, include and layout stays
/// in its own, and the functions of a page are found in what the page shows and loads.
#[cfg(feature = "lang-javascript")]
#[test]
fn ejs_views_stay_in_their_application() -> TestResult {
    let root = support::exclusive_dir("ejs-applications")?;
    write(
        &root,
        &[
            (
                "shop/app.js",
                "const path = require('path');\nconst views = path.join(__dirname, 'views');\napp.set('views', [views]);\napp.locals.format = { price(value) { return value; } };\napp.get('/', function home(req, res) {\n  res.status(200).render('page', { title: 'x' });\n});\n",
            ),
            (
                "admin/app.js",
                "import layouts from 'express-ejs-layouts';\napp.set('views', path.join(import.meta.dirname, 'pages'));\napp.set('layout', 'frame');\nexport function start(req, res) { res.render('page'); }\nchart.render('page');\n",
            ),
            (
                "shop/views/page.ejs",
                "Größe <%# include('old') %>\n<%- include('parts/head') %>\n<%= format.price(1) %>\n<p onclick=\"toggle('<%= id %>')\"></p>\n<script>\n  const row = `<b onclick=\"remove('${id}')\">`;\n  function remove(id) {}\n</script>\n",
            ),
            (
                "shop/views/parts/head.ejs",
                "<script src=\"/js/page.min.js?v=1\"></script>\n<%- include('foot') %>\n",
            ),
            ("shop/views/foot.ejs", "<i></i>\n"),
            ("shop/views/old.ejs", "<i></i>\n"),
            ("shop/public/js/page.js", "function toggle(id) {}\n"),
            ("shop/public/js/page.min.js", "function toggle(a) {}\n"),
            ("other/public/js/page.js", "function toggle(id) {}\n"),
            ("admin/pages/page.ejs", "<b></b>\n"),
            ("admin/pages/frame.ejs", "<%- body %>\n"),
        ],
    )?;
    let page = "shop/views/page.ejs";
    let at = |line: u32| format!("{page}:{line}");
    let targets = |root: &Path, home: &str, foot: &[&str]| {
        users_of(
            root,
            &[
                (page, &[home]),
                ("admin/pages/page.ejs", &["admin/app.js:4"]),
                ("admin/pages/frame.ejs", &["admin/pages/page.ejs:1"]),
                ("shop/views/parts/head.ejs", &[&at(2)]),
                ("shop/views/old.ejs", &[]),
                ("shop/views/foot.ejs", foot),
                ("shop/app.js::price", &[&at(3)]),
                ("shop/public/js/page.js::toggle", &[&at(4)]),
                ("other/public/js/page.js::toggle", &[]),
                ("shop/views/page.ejs::remove", &[&at(6)]),
            ],
        )
    };
    targets(&root, "shop/app.js:6", &["shop/views/parts/head.ejs:2"])?;

    // One folder instead of a list: EJS looks for an include beside the template alone.
    write(
        &root,
        &[(
            "shop/app.js",
            "const path = require('path');\napp.set('views', path.join(__dirname, 'views'));\napp.locals.format = { price(value) { return value; } };\napp.get('/', function home(req, res) {\n  res.render('page');\n});\n",
        )],
    )?;
    targets(&root, "shop/app.js:5", &[])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Names that mean something else: other applications and engines, the other program of a
/// template, values that a render call hands over.
#[cfg(feature = "lang-javascript")]
#[test]
fn ejs_names_that_mean_something_else_reach_nothing() -> TestResult {
    let root = support::exclusive_dir("ejs-decoys")?;
    write(
        &root,
        &[
            (
                "admin/app.js",
                "app.set('views', path.join(__dirname, 'views'));\napp.locals.fmt = (x) => x;\nres.render('index');\n",
            ),
            (
                "shop/app.js",
                "app.set('views', __dirname + '/views');\nres.render('index', { fmt: q.fmt });\n$(x).render('two');\nchart(x).render('two');\n",
            ),
            (
                "plain/server.js",
                "const app = express();\napp.get('/', (req, res) => { res.render('index'); });\n",
            ),
            (
                "pug/app.js",
                "app.set('views', `${__dirname}/views`);\napp.set('view engine', 'pug');\nres.render('index');\n",
            ),
            (
                "pair/app.js",
                "const one = express();\nconst two = express();\none.set('views', path.join(__dirname, 'one'));\ntwo.set('views', path.join(__dirname, 'two'));\none.get('/', (req, res) => { res.render('index'); });\ntwo.get('/', (req, res) => { res.render('index'); });\n",
            ),
            ("admin/views/index.ejs", "<i></i>\n"),
            (
                "shop/views/index.ejs",
                "<%= fmt(1) %>\n<% function both(a) {} %>\n<%= save() %>\n<script>\nfunction save() { return u.replace(/^https?:\\/\\//, ''); }\nfunction include(n) {}\ninclude('two'); both(2);\n</script>\n<b onclick=\"both(1)\" data-once=\"nav {menu\"></b>\n<% // note %><%= both(3) %>\n",
            ),
            ("shop/views/two.ejs", "<i></i>\n"),
            ("plain/views/index.ejs", "<i></i>\n"),
            ("pug/views/index.ejs", "<i></i>\n"),
            ("pair/one/index.ejs", "<i></i>\n"),
            ("pair/two/index.ejs", "<i></i>\n"),
        ],
    )?;
    let page = "shop/views/index.ejs";
    let at = |line: u32| format!("{page}:{line}");
    users_of(
        &root,
        &[
            ("admin/views/index.ejs", &["admin/app.js:3"]),
            (page, &["shop/app.js:2"]),
            ("plain/views/index.ejs", &["plain/server.js:2"]),
            ("pug/views/index.ejs", &[]),
            ("pair/one/index.ejs", &["pair/app.js:5"]),
            ("pair/two/index.ejs", &["pair/app.js:6"]),
            ("shop/views/two.ejs", &[]),
            ("admin/app.js::fmt", &[]),
            ("shop/views/index.ejs::both", &[&at(10)]),
            ("shop/views/index.ejs::save", &[]),
            ("shop/views/index.ejs::include", &[&at(7)]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Two roles with a template of equal name and a web application: what a template reads, extends
/// and calls, and what an edit of the loader side changes.
#[cfg(feature = "lang-python")]
#[test]
fn jinja_templates_reach_their_role_and_application() -> TestResult {
    let root = support::exclusive_dir("jinja-roles")?;
    let site =
        "# {{ port }}\n{% for port in ports %}{{ port.name }}{% endfor %}\nuser {{ user }}\n";
    write(
        &root,
        &[
            (
                "roles/web/tasks/main.yml",
                "- name: Config\n  ansible.builtin.template:\n    src: site.conf.j2\n    dest: /etc/a\n- name: Facts\n  set_fact:\n    ports: [1]\n",
            ),
            ("roles/web/defaults/main.yml", "port: 80\n"),
            ("roles/web/vars/Debian.yml", "user: www-data\n"),
            ("roles/web/vars/RedHat.yml", "user: nginx\n"),
            ("roles/web/templates/site.conf.j2", site),
            (
                "roles/db/tasks/main.yml",
                "- template: src=site.conf.j2 dest=/etc/b\n",
            ),
            ("roles/db/defaults/main.yml", "port: 5432\n"),
            ("roles/db/templates/site.conf.j2", site),
            (
                "app/views.py",
                "from flask import render_template\n\n\n@app.template_filter('money')\ndef as_money(value):\n    return value\n\n\ndef home():\n    return render_template('page.html', tool=tool)\n\n\ndef tool():\n    return 1\n",
            ),
            (
                "app/templates/page.html",
                "{% extends 'base.html' %}\n{% from 'lib.html' import field as f %}\n{% block body %}\n{{ f(1) }}\n{{ 3 | money }}\n{{ tool() }}\n{% include 'part.html' %}\n{% raw %}{{ f(2) }}{% endraw %}\n<h1>Title</h1>\n{% endblock %}\n",
            ),
            (
                "app/templates/base.html",
                "{% block body %}{% endblock %}\n{% block foot %}{% endblock %}\n",
            ),
            (
                "app/templates/lib.html",
                "{% macro field(x) %}{{ x }}{% endmacro %}\n",
            ),
            ("app/templates/part.html", "{{ f(3) }}\n"),
            (
                "other/templates/base.html",
                "{% block body %}{% endblock %}\n",
            ),
        ],
    )?;
    let page = |line: u32| format!("app/templates/page.html:{line}");
    let web = |line: u32| format!("roles/web/templates/site.conf.j2:{line}");
    users_of(
        &root,
        &[
            (
                "roles/web/templates/site.conf.j2",
                &["roles/web/tasks/main.yml:3"],
            ),
            (
                "roles/db/templates/site.conf.j2",
                &["roles/db/tasks/main.yml:1"],
            ),
            ("roles/web/defaults/main.yml::port", &[&web(1)]),
            (
                "roles/db/defaults/main.yml::port",
                &["roles/db/templates/site.conf.j2:1"],
            ),
            ("roles/web/vars/Debian.yml::user", &[&web(3)]),
            ("roles/web/vars/RedHat.yml::user", &[&web(3)]),
            ("roles/web/tasks/main.yml::ports", &[&web(2)]),
            ("app/templates/page.html", &["app/views.py:10"]),
            ("app/templates/base.html", &[&page(1)]),
            ("app/templates/base.html::body", &[&page(3)]),
            ("other/templates/base.html::body", &[]),
            (
                "app/templates/lib.html::field",
                &[&page(2), &page(4), "app/templates/part.html:1"],
            ),
            ("app/views.py::as_money", &[&page(5)]),
            ("app/views.py::tool", &["app/views.py:10", &page(6)]),
        ],
    )?;

    // Another layout and another registered function.
    write(
        &root,
        &[
            (
                "app/templates/page.html",
                "{% extends '../../other/templates/base.html' %}\n{% block body %}{{ 3 | money }}{% endblock %}\n",
            ),
            (
                "app/views.py",
                "def as_money(value):\n    return value\n\n\ndef cents(value):\n    return value\n\n\nenv.filters['money'] = cents\n",
            ),
        ],
    )?;
    users_of(
        &root,
        &[
            ("app/templates/base.html::body", &[]),
            ("app/views.py::as_money", &[]),
            ("app/views.py::cents", &["app/views.py:9", &page(2)]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Names that Jinja or Python give another meaning, and applications that only look alike.
#[cfg(feature = "lang-python")]
#[test]
fn jinja_names_that_mean_something_else_reach_nothing() -> TestResult {
    let root = support::exclusive_dir("jinja-decoys")?;
    write(
        &root,
        &[
            (
                "web/a.py",
                "from datetime import datetime\nfrom web.lib import make, money\n\n\ndef config():\n    return 1\n\n\ndef page(request, config):\n    user = load()\n    return render(request, 'page.html', {'config': config, 'user': user, 'money': money})\n\n\nenv.globals['today'] = datetime.today\nenv.filters['cut'] = make(1)\nrender('a.py')\n",
            ),
            (
                "web/lib.py",
                "def money():\n    return 1\n\n\ndef make(x):\n    return x\n",
            ),
            (
                "other/b.py",
                "def user():\n    return 1\n\n\nclass Repo:\n    def today(self):\n        return 1\n\n\ndef cents(x):\n    return x\n\n\nenv.filters['cents'] = cents\n",
            ),
            (
                "web/templates/page.html",
                "{{ config() }}{{ user() }}{{ today() }}\n{{ money() }}\n{{ 1 | cut }}{{ 1 | cents }}\n{% comment %}{% include 'old.html' %}{% endcomment %}\n{% verbatim %}{% include 'old.html' %}{% endverbatim %}\n{% extends 'twin.html' %}{% block q %}{% endblock %}\n{% block a %}{% import 'lib.html' as m %}{{ m.row() }}{% endblock %}\n{% block b %}{% for m in rows %}{{ m.row() }}{% endfor %}{% endblock %}\n{% from 'lib.html' import inner %}\n<h1>{{ heading }} Hello world</h1>\n",
            ),
            ("web/templates/old.html", "<b></b>\n"),
            (
                "web/templates/lib.html",
                "{% macro row() %}{% endmacro %}{% with %}{% set inner = 1 %}{% endwith %}\n",
            ),
            ("one/templates/twin.html", "{% block q %}{% endblock %}\n"),
            ("two/templates/twin.html", "{% block q %}{% endblock %}\n"),
            (
                "roles/web/templates/a.j2",
                "{% set port = port | default(1) %}\n{% for listen in ports %}{% include 'b.j2' %}{% endfor %}\n{% macro m() %}{% if x %}{% set name = 1 %}{% else %}{% set name = 2 %}{% endif %}{{ name }}{% endmacro %}\n",
            ),
            ("roles/web/templates/b.j2", "{{ listen }}\n"),
            (
                "roles/web/defaults/main.yml",
                "port: 80\nlisten: 1\nname: secret-value\n",
            ),
            ("roles/db/defaults/main.yml", "port: 81\n"),
            (
                "config/vars/deploy.yaml",
                "apiVersion: v1\nkind: Pod\nmetadata: {}\n",
            ),
        ],
    )?;
    let page = |line: u32| format!("web/templates/page.html:{line}");
    let role = "roles/web/defaults/main.yml";
    users_of(
        &root,
        &[
            ("web/a.py::config", &[]),
            ("other/b.py::user", &[]),
            ("other/b.py::today", &[]),
            ("web/lib.py::make", &["web/a.py:15"]),
            ("web/lib.py::money", &["web/a.py:11", &page(2)]),
            ("web/templates/old.html", &[]),
            ("web/templates/lib.html::row", &[&page(7)]),
            ("web/a.py", &[]),
            (&format!("{role}::port"), &["roles/web/templates/a.j2:1"]),
            (&format!("{role}::listen"), &[]),
            (&format!("{role}::name"), &[]),
        ],
    )?;
    // Two applications can give the layout, another one registers the filter: a guess.
    let show = |target: &str| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["show", target, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    for target in ["one/templates/twin.html::q", "other/b.py::cents"] {
        let shown = show(target)?;
        let line = shown.lines().find(|line| line.contains("page.html"));
        assert!(line.is_some_and(|line| line.contains('?')), "{shown}");
    }
    assert!(show("web/templates/page.html")?.contains("{{ heading }} Hello world"));
    assert!(!show(&format!("{role}::name"))?.contains("secret-value"));
    let missing = support::command(BINARY, &root)
        .args(["show", "apiVersion", "-C"])
        .arg(&root)
        .output()?;
    assert!(!missing.status.success());
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A job, two programs and a copybook that both rename: which paragraph, item and program a name
/// reaches, and what moves when a paragraph, a rule or a program changes.
#[test]
fn cobol_names_follow_programs_copybooks_and_jobs() -> TestResult {
    let root = support::exclusive_dir("cobol-names")?;
    let program = |name: &str, tag: &str, steps: &str| {
        format!(
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. {name}.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       COPY ROWS REPLACING ==:T:== BY =={tag}==.\n       01  TOTAL PIC 9(5).\n       PROCEDURE DIVISION.\n{steps}"
        )
    };
    let main = |last: &str| {
        program(
            "MAINPGM",
            "WS",
            &format!(
                "       START-1.\n           PERFORM STEP-A THRU {last}\n           CALL 'SUBPGM' USING TOTAL.\n      *    PERFORM GHOST\n       STEP-A.\n           ADD WS-COUNT TO TOTAL.\n       STEP-B.\n           DISPLAY 'PERFORM GHOST'.\n       STEP-C.\n           EXIT.\n       GHOST.\n           EXIT.\n"
            ),
        )
    };
    let sub = program(
        "SUBPGM",
        "LK",
        "       STEP-B.\n           MOVE 1 TO LK-COUNT.\n           MOVE 2 TO TOTAL.\n",
    );
    write(
        &root,
        &[
            ("cbl/MAINPGM.cbl", &main("STEP-B")),
            ("cbl/SUBPGM.cbl", &sub),
            (
                "copy/ROWS.cpy",
                "       01  :T:-ROW.\n           05  :T:-COUNT  PIC 9(4).\n",
            ),
            (
                "jcl/NIGHT.jcl",
                "//NIGHT   JOB (A),'B'\n//RUN     EXEC PGM=MAINPGM\n//* EXEC PGM=SUBPGM\n",
            ),
        ],
    )?;
    let at = |line: u32| format!("cbl/MAINPGM.cbl:{line}");
    users_of(
        &root,
        &[
            ("cbl/MAINPGM.cbl::MAINPGM", &["jcl/NIGHT.jcl:2"]),
            ("cbl/SUBPGM.cbl::SUBPGM", &[&at(10)]),
            ("cbl/MAINPGM.cbl::STEP-A", &[&at(9)]),
            ("cbl/MAINPGM.cbl::STEP-B", &[&at(9)]),
            ("cbl/SUBPGM.cbl::STEP-B", &[]),
            ("cbl/MAINPGM.cbl::STEP-C", &[]),
            ("cbl/MAINPGM.cbl::GHOST", &[]),
            ("cbl/MAINPGM.cbl::TOTAL", &[&at(10), &at(13)]),
            ("cbl/SUBPGM.cbl::TOTAL", &["cbl/SUBPGM.cbl:10"]),
        ],
    )?;
    let count = |root: &Path| users(root, "copy/ROWS.cpy:2");
    assert_eq!(count(&root)?, [at(13), "cbl/SUBPGM.cbl:9".to_owned()]);

    // The range ends one paragraph later, the second program gives the items another name.
    write(
        &root,
        &[
            ("cbl/MAINPGM.cbl", &main("STEP-C")),
            ("cbl/SUBPGM.cbl", &sub.replace("BY ==LK==", "BY ==ZZ==")),
        ],
    )?;
    users_of(
        &root,
        &[
            ("cbl/MAINPGM.cbl::STEP-B", &[&at(9)]),
            ("cbl/MAINPGM.cbl::STEP-C", &[&at(9)]),
            ("cbl/MAINPGM.cbl::GHOST", &[]),
        ],
    )?;
    assert_eq!(count(&root)?, [at(13)]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Names that only look alike in COBOL and JCL: whole words of a rule, libraries, procedures and
/// files of another job or program, functions that no linker sees.
#[test]
fn cobol_names_that_mean_something_else_reach_nothing() -> TestResult {
    let root = support::exclusive_dir("cobol-decoys")?;
    let program = |name: &str, data: &str, steps: &str| {
        format!(
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. {name}.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n{data}       PROCEDURE DIVISION.\n{steps}"
        )
    };
    let row = "       01  :T:-ROW.\n           05  :T:-ID PIC 9.\n";
    write(
        &root,
        &[
            (
                "cbl/ONE.cbl",
                &program(
                    "ONE",
                    "       COPY IDS REPLACING ==ID== BY ==WS-ID==.\n       COPY ROW OF LIBB REPLACING ==:T:== BY ==B==.\n",
                    "       M.\n           MOVE 1 TO ORDER-ID.\n           MOVE 2 TO WS-ID.\n           MOVE 3 TO ORDER-WS-ID.\n           MOVE 4 TO B-ID.\n           CALL 'init'.\n",
                ),
            ),
            (
                "cbl/IDS.cpy",
                "       01  R.\n           05  ID PIC 9.\n           05  ORDER-ID PIC 9.\n",
            ),
            ("cbl/ROW.cpy", row),
            ("libb/ROW.cpy", row),
            ("c/x.c", "static int init(void) { return 1; }\n"),
            (
                "cbl/TWO.cbl",
                &format!(
                    "{}{}",
                    program(
                        "AA",
                        "",
                        "       M.\n           GOBACK.\n       END PROGRAM AA.\n"
                    ),
                    "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. BB.\n       ENVIRONMENT DIVISION.\n       INPUT-OUTPUT SECTION.\n       FILE-CONTROL.\n           SELECT INF ASSIGN TO INDD.\n       PROCEDURE DIVISION.\n       M.\n           GOBACK.\n",
                ),
            ),
            (
                "jcl/A.jcl",
                "//JOBA JOB (A)\n//INNER PROC\n//S1 EXEC PGM=AA\n//INDD DD DSN=A\n// PEND\n//S2 EXEC INNER\n",
            ),
            ("jcl/B.jcl", "//JOBB JOB (A)\n//S3 EXEC INNER\n"),
            ("other/dialog.dcl", "hello : dialog { label = \"x\"; }\n"),
            (
                "other/pay.prc",
                "CREATE OR REPLACE PROCEDURE payments AS BEGIN NULL; END;\n",
            ),
        ],
    )?;
    let at = |line: u32| format!("cbl/ONE.cbl:{line}");
    users_of(
        &root,
        &[
            ("cbl/IDS.cpy:2", &[&at(5), &at(10)]),
            ("cbl/IDS.cpy:3", &[&at(9)]),
            ("cbl/ROW.cpy", &[]),
            ("libb/ROW.cpy", &[&at(6)]),
            ("libb/ROW.cpy:2", &[&at(12)]),
            ("c/x.c::init", &[]),
            ("cbl/TWO.cbl::INF", &[]),
            ("jcl/A.jcl::INNER", &["jcl/A.jcl:6"]),
        ],
    )?;
    let output = support::command(BINARY, &root)
        .args(["map", "-C"])
        .arg(&root)
        .output()?;
    let map = String::from_utf8(output.stdout)?;
    assert!(map.contains("cobol:5") && map.contains("sql:1"), "{map}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A page of XAML is a part of its class: bindings, handlers, resources and names reach what the
/// framework finds, and nothing of a neighbour that looks the same.
#[test]
fn xaml_pages_follow_their_class_context_and_resources() -> TestResult {
    let root = support::exclusive_dir("xaml-pages")?;
    let head = "xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\" xmlns:x=\"http://schemas.microsoft.com/winfx/2006/xaml\" xmlns:m=\"using:Shop.Models\"";
    let page = |name: &str, body: &str| {
        format!("<Page x:Class=\"Shop.Views.{name}\" {head}>\n{body}\n</Page>\n")
    };
    write(
        &root,
        &[
            (
                "Shop.csproj",
                "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n",
            ),
            (
                "App.xaml",
                &format!(
                    "<Application x:Class=\"Shop.App\" {head}><Application.Resources>\n<Brush x:Key=\"Ink\"/>\n</Application.Resources></Application>\n"
                ),
            ),
            (
                "Views/Main.xaml",
                &page(
                    "Main",
                    "<Text x:Name=\"Title\" Text=\"{x:Bind Model.Name}\"/>\n<Button Click=\"Save\" Tapped=\"{x:Bind Model.Load}\" Ink=\"{StaticResource Ink}\"/>\n<List ItemsSource=\"{x:Bind Model.Rows}\"><List.ItemTemplate><DataTemplate x:DataType=\"m:Row\">\n<Text Text=\"{x:Bind Name}\"/></DataTemplate></List.ItemTemplate></List>\n<Text Text=\"{x:Static m:Text.Default}\"/>",
                ),
            ),
            (
                "Views/Main.xaml.cs",
                "namespace Shop.Views;\npublic sealed partial class Main : Page {\n  public Shop.Models.Basket Model { get; } = new();\n  public Main() { Title.Text = \"\"; }\n  void Save(object sender, object e) { }\n}\n",
            ),
            (
                "Views/Other.xaml",
                &page(
                    "Other",
                    "<Page.Resources><Brush x:Key=\"Own\"/></Page.Resources>\n<Text x:Name=\"Title\" Text=\"{Binding Name}\"/>\n<!-- <Button Click=\"Save\"/> -->\n<Button Content=\"Save\" Ink=\"{StaticResource Gone}\"/>",
                ),
            ),
            (
                "Views/Other.xaml.cs",
                "namespace Shop.Views;\npublic partial class Other { void Save(object sender, object e) { } }\n",
            ),
            (
                "Models.cs",
                "namespace Shop.Models;\npublic class Row {\n  public string Name { get; set; }\n}\npublic class Basket {\n  public string Name { get; set; }\n  public System.Collections.Generic.List<Row> Rows { get; } = new();\n  public void Load() { }\n}\npublic class Text {\n  public static string Default { get; } = \"\";\n}\n",
            ),
            (
                "Far.cs",
                "namespace Far.Shop.Models;\npublic class Row {\n  public string Name { get; set; }\n}\n",
            ),
            ("README.md", "# Guide\n\n## Basket\n\ntext\n"),
        ],
    )?;
    let main = |line: u32| format!("Views/Main.xaml:{line}");
    users_of(
        &root,
        &[
            ("App.xaml::Ink", &[&main(3)]),
            ("Views/Main.xaml::Title", &["Views/Main.xaml.cs:4"]),
            ("Views/Other.xaml::Title", &[]),
            ("Views/Other.xaml::Own", &[]),
            ("Views/Main.xaml.cs::Main.Save", &[&main(3)]),
            ("Views/Other.xaml.cs::Other.Save", &[]),
            ("Models.cs::Basket.Load", &[&main(3)]),
        ],
    )?;
    let show = |name: &str| -> io::Result<String> {
        let output = support::command(BINARY, &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let uses = |card: &str| -> Vec<String> {
        let lines = card.lines().filter(|line| line.starts_with("r "));
        lines
            .filter_map(|line| line.split(' ').next_back().map(str::to_owned))
            .collect()
    };
    for (field, expected) in [
        ("Models.cs::Basket.Name", vec![main(2)]),
        ("Models.cs::Basket.Rows", vec![main(4)]),
        ("Models.cs::Row.Name", vec![main(5)]),
        ("Models.cs::Text.Default", vec![main(6)]),
        ("Far.cs::Row.Name", Vec::new()),
        (
            "Views/Main.xaml.cs::Main.Model",
            vec!["Views/Main.xaml:3,4".to_owned(), ":2".to_owned()],
        ),
    ] {
        let card = show(field)?;
        assert_eq!(uses(&card), expected, "{field}: {card}");
    }
    // One card for the class: its code and its markup, no heading instead of it.
    let card = show("Main")?;
    assert!(
        card.starts_with("Views/Main.xaml.cs:2-6 class Main")
            && card.contains("Views/Main.xaml:1-7 class Main"),
        "{card}"
    );
    assert!(show("Basket")?.starts_with("Models.cs:5-9 class Basket"));
    // The type of a template moves its bindings at the next question.
    let markup = root.join("Views/Main.xaml");
    let changed =
        fs::read_to_string(&markup)?.replace("x:DataType=\"m:Row\"", "x:DataType=\"m:Basket\"");
    fs::write(&markup, changed)?;
    assert_eq!(uses(&show("Models.cs::Row.Name")?), Vec::<String>::new());
    assert_eq!(
        uses(&show("Models.cs::Basket.Name")?),
        ["Views/Main.xaml:5", ":2"]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The places that read a field or use a symbol, inferred ones with `?`.
fn readers(root: &Path, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", name, "--all", "-C"])
        .arg(root)
        .output()?;
    let card = String::from_utf8(output.stdout)?;
    let mut found = Vec::new();
    let mut path = "";
    for line in card.lines() {
        // `r Main A.xaml:3,4?`, then `< Page :7 uses` for the same file.
        let marked = line.split_once(' ');
        let Some((_, rest)) = marked.filter(|(mark, _)| matches!(*mark, "r" | "<")) else {
            continue;
        };
        let place = rest.split(' ').find_map(|word| {
            let (path, lines) = word.rsplit_once(':')?;
            lines
                .starts_with(|ch: char| ch.is_ascii_digit())
                .then_some((path, lines))
        });
        let Some((stated, lines)) = place else {
            continue;
        };
        if !stated.is_empty() {
            path = stated;
        }
        let guess = if line.contains('?') { "?" } else { "" };
        for at in lines.trim_end_matches('?').split(',') {
            found.push(format!("{path}:{at}{guess}"));
        }
    }
    found.sort();
    Ok(found)
}

/// What looks like a binding, a handler, a resource or an element but is none for the framework.
#[test]
fn xaml_lookalikes_mean_what_the_framework_does() -> TestResult {
    let root = support::exclusive_dir("xaml-lookalikes")?;
    let avalonia = "xmlns=\"https://github.com/avaloniaui\" xmlns:x=\"x\" xmlns:m=\"using:M\"";
    let wpf = "xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\" xmlns:x=\"x\" xmlns:m=\"clr-namespace:M\" xmlns:d=\"http://schemas.microsoft.com/expression/blend/2008\" xmlns:mc=\"mc\" mc:Ignorable=\"d z\" xmlns:z=\"urn:z\"";
    write(
        &root,
        &[
            (
                "A.axaml",
                &format!(
                    "<Page x:Class=\"V.A\" {avalonia} x:DataType=\"m:Main\" x:Name=\"Root\">\n<T Text=\"{{Binding Name}}\" DataContext=\"{{Binding Item}}\"/>\n<P><P.DataContext><Binding Path=\"Item\"/></P.DataContext>\n<T Text=\"{{Binding Name}}\"/></P>\n<B x:DataType=\"x:String\"><T Text=\"{{Binding Size}}\"/></B>\n<L><L.ItemTemplate><DataTemplate x:DataType=\"m:Item\">\n<T Command=\"{{Binding DataContext.Save, ElementName=Root}}\" Text=\"{{ReflectionBinding Size}}\"/>\n</DataTemplate></L.ItemTemplate></L>\n<T Text=\"{{x:Bind ((m:Item)Item).Size}}\"/>\n</Page>\n"
                ),
            ),
            (
                "B.xaml",
                &format!(
                    "<Page x:Class=\"V.B\" {wpf}>\n<T Label=\"Save\" CommandParameter=\"Save\" x:Name=\"Head\"/>\n<z:B Click=\"Save\"/><m:Item Name=\"Bob\" Fired=\"Save\" Size=\"Save\"/>\n<Button Click=\"Save\"/>\n<T Text=\"{{Binding Name}}\"/>\n</Page>\n"
                ),
            ),
            (
                "B.xaml.cs",
                "namespace V;\npublic partial class B {\n  public B() { Head.Text = \"\"; this.Head.X = 1; }\n  void Local(object a) { var Head = 1; Use(Head); }\n  void Lambda() { Run(Head => Head.X); Use(a is int Head, Head); }\n  void Init() { var d = new Chart { Head = \"x\", DataContext = new M.Main() }; }\n  void Save(object a, object b) { }\n}\nclass Chart { public string Head; string F() { return Head; } }\n",
            ),
            (
                "M.cs",
                "namespace M;\npublic class Main { public string Name { get; set; } public Item Item { get; } public string Size { get; } public object Save { get; } }\npublic class Item { public string Name { get; set; } public string Size { get; set; } public object Save { get; } public event EventHandler Fired; }\n",
            ),
            (
                "R.xaml",
                &format!(
                    "<Page x:Class=\"V.R\" {wpf}>\n<Page.Resources>\n<C x:Key=\"Ink\"/><Style TargetType=\"m:Item\"/>\n</Page.Resources>\n<G><G.Resources><ResourceDictionary><ResourceDictionary.MergedDictionaries>\n<ResourceDictionary Source=\"Dark.xaml\"/>\n</ResourceDictionary.MergedDictionaries></ResourceDictionary></G.Resources>\n<T Ink=\"{{StaticResource Ink}}\"/></G>\n<T Ink=\"{{StaticResource Ink}}\" Only=\"{{StaticResource Only}}\" Style=\"{{StaticResource {{x:Type z:Item}}}}\"/>\n</Page>\n"
                ),
            ),
            (
                "Dark.xaml",
                &format!(
                    "<ResourceDictionary {wpf}>\n<C x:Key=\"Ink\"/>\n<C x:Key=\"Only\"/>\n</ResourceDictionary>\n"
                ),
            ),
        ],
    )?;
    for (name, expected) in [
        // Attribute order means nothing, an element can be a binding, an unknown context hides.
        (
            "M.cs::Item.Name",
            vec!["A.axaml:2", "A.axaml:4", "B.xaml:3"],
        ),
        ("M.cs::Main.Name", vec![]),
        ("M.cs::Main.Size", vec![]),
        (
            "M.cs::Item.Size",
            vec!["A.axaml:7?", "A.axaml:9", "B.xaml:3"],
        ),
        ("M.cs::Main.Save", vec!["A.axaml:7"]),
        ("M.cs::Item.Save", vec![]),
        // A text is no handler, an event of the project is one.
        ("B.xaml.cs::B.Save", vec!["B.xaml:3", "B.xaml:4"]),
        ("B.xaml::Head", vec!["B.xaml.cs:3"]),
        ("Dark.xaml::Ink", vec!["R.xaml:8"]),
        ("R.xaml::Ink", vec!["R.xaml:9"]),
        ("Dark.xaml::Only", vec!["R.xaml:9?"]),
        ("R.xaml::{x:Type M.Item}", vec![]),
    ] {
        assert_eq!(readers(&root, name)?, expected, "{name}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The parts of a `partial` type are one type: of one namespace, project and number of type
/// parameters.
#[test]
fn partial_types_are_joined_where_the_compiler_joins_them() -> TestResult {
    let root = support::exclusive_dir("partial-types")?;
    write(
        &root,
        &[
            (
                "P/P.csproj",
                "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n",
            ),
            (
                "Q/Q.csproj",
                "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n",
            ),
            (
                "P/A.cs",
                "namespace N;\npublic partial class Row {\n  string Mine;\n  int F() { return Extra + Inner().Deep; }\n  partial class In { int A() { return B(); } }\n}\n",
            ),
            (
                "P/B.cs",
                "namespace N;\npublic partial class Row {\n  int Extra;\n  Row Inner() { return this; }\n  partial class In { int B() { return 1; } }\n}\n",
            ),
            (
                "P/C.cs",
                "namespace N;\npublic partial class Row<T> {\n  int Only;\n  void G() { var a = Extra; }\n}\n",
            ),
            (
                "P/D.cs",
                "namespace O {\n  partial class Row { int Far; }\n}\nnamespace N {\n  class X { }\n  class Y { }\n}\n",
            ),
            (
                "Q/A.cs",
                "namespace N;\npublic partial class Row {\n  int Other;\n}\n",
            ),
            (
                "P/Vm.cs",
                "namespace N;\npartial class Va {\n  [ObservableProperty] string _name;\n  void M() { Name = \"\"; }\n}\npartial class Vb {\n  [ObservableProperty] string _name;\n  string M() { return Name; }\n}\n",
            ),
        ],
    )?;
    for (name, expected) in [
        ("P/B.cs::Row.Extra", vec!["P/A.cs:4"]),
        ("P/B.cs::Row.In.B", vec!["P/A.cs:5"]),
        ("P/Vm.cs::Vb._name", vec!["P/Vm.cs:8"]),
    ] {
        assert_eq!(readers(&root, name)?, expected, "{name}");
    }
    let output = support::command(BINARY, &root)
        .args(["show", "P/A.cs::Row", "-C"])
        .arg(&root)
        .output()?;
    let card = String::from_utf8(output.stdout)?;
    assert!(
        card.contains("f Mine") && card.contains("f Extra"),
        "{card}"
    );
    for other in ["f Only", "f Far", "f Other"] {
        assert!(!card.contains(other), "{other}: {card}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn go_return_separates_the_pending_error_from_deferred_writes() -> io::Result<()> {
    let root = support::exclusive_dir("go-pending-error")?;
    let code = r#"package flow
import "errors"
func save(open bool, write, close func() error) (a, b int, result error) {
    if !open { return 0, 0, errors.New("closed") }
    defer func() { result = errors.Join(result, close()) }()
    return 1, /* offset */ 2, write()
}
"#;
    let show = |source: &str, name: &str, json: bool| -> io::Result<String> {
        fs::write(root.join("save.go"), source)?;
        let mut command = support::command(BINARY, &root);
        command.args(["show", name, "--exact", "-C"]).arg(&root);
        if json {
            command.arg("--json");
        }
        let output = command.output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let card = show(code, "save", false)?;
    assert!(
        card.contains("scope save.go:6+")
            && card.contains("return | pending result = write() | registered :5+")
            && card.contains("result = errors.Join(result, close())"),
        "{card}"
    );
    let early = show(code, "save.go:4", false)?;
    assert!(
        early.contains("pending result = errors.New(\"closed\") | skipped :5+")
            && !early.contains("pending result = write()"),
        "{early}"
    );
    let joined = code.replace(
        "return 1, /* offset */ 2, write()",
        "return 1, 2, errors.Join(\n        write(),\n        close(),\n    )",
    );
    let both = show(&joined, "save.go:6", false)?;
    assert!(
        both.contains(
            "pending result = :6 errors.Join( :7 write(), :8 close(), :9 ) | registered :5+"
        ),
        "{both}"
    );
    let converted = r#"package flow
import "fmt"
func save(write, close func() error) (result error) {
    result = write()
    if secondary := close(); secondary != nil && result != nil {
        return fmt.Errorf(
            "release: %w", result)
    }
    return result
}
"#;
    let wrapped = show(converted, "save.go:6", false)?;
    assert!(wrapped.contains("pending result = :6 fmt.Errorf( :7 \"release: %w\", result) | init :5 secondary := close()") && !wrapped.contains("registered "), "{wrapped}");
    let swapped = converted.replace("%w\", result)", "%w\", secondary)");
    let revised = show(&swapped, "save.go:6", true)?;
    assert!(
        revised.contains("secondary) | init :5 secondary := close()")
            && !revised.contains(", result)"),
        "{revised}"
    );
    let updated = converted
        .replace("        return fmt.Errorf(", "        result = fmt.Errorf(")
        .replace("result)\n    }", "result)\n        return\n    }");
    let bare = show(&updated, "save.go:8", false)?;
    assert!(
        bare.contains("pending result :6 result = fmt.Errorf( :7 \"release: %w\", result)"),
        "{bare}"
    );
    let replaced = code.replace("errors.Join(result, close())", "close()");
    let changed = show(&replaced, "save.go:6", true)?;
    assert!(
        changed.contains("pending result = write() | registered :5+")
            && changed.contains("result = close()")
            && !changed.contains("errors.Join"),
        "{changed}"
    );
    let bare = code.replace(
        "return 1, /* offset */ 2, write()",
        "result = write()\n    return",
    );
    let previous = show(&bare, "save.go:7", false)?;
    assert!(
        previous.contains("pending result :6 result = write()"),
        "{previous}"
    );
    let wrapped = bare.replace(
        "    return\n",
        "    if result != nil { result = translate(result) }\n    return\n",
    );
    let card = show(&wrapped, "save", false)?;
    assert!(
        card.contains(
            "pending result :6 result = write() :7 if result != nil { result = translate(result) }"
        ),
        "{card}"
    );
    let local = wrapped.replace("if result != nil", "if result := read(); result != nil");
    let card = show(&local, "save", false)?;
    assert!(!card.contains("translate(result)"), "{card}");
    let early = code.replace(
        "if !open { return 0, 0, errors.New(\"closed\") }",
        "if result := read(); result != nil { return 0, 0, result }",
    );
    let card = show(&early, "save.go:4", true)?;
    assert!(
        card.contains("pending result :4 result := read() | skipped"),
        "{card}"
    );
    let unnamed = r#"package flow
import "fmt"
func save(write func() error) error {
    if err := write(); err != nil {
        return fmt.Errorf("save: %v", err)
    }
    return nil
}
"#;
    let message = show(unnamed, "save.go:5", false)?;
    assert!(
        message.contains(r#"pending #1 = fmt.Errorf("save: %v", err) | init :4 err := write()"#),
        "{message}"
    );
    let cause = show(&unnamed.replace("%v", "%w"), "save.go:5", true)?;
    assert!(
        cause.contains("save: %w") && !cause.contains("%v"),
        "{cause}"
    );
    let tuple = r#"package flow
func save(write func() error) (int, error, func() error) {
    return 0, /* value */ write(), write
}
"#;
    let second = show(tuple, "save.go:3", true)?;
    assert!(second.contains("pending #2 = write()"), "{second}");
    for other in [
        tuple.replace("0, /* value */ write(), write", "allResults()"),
        tuple.replace("int, error,", "error, error,"),
        tuple.replace("int, error,", "int, int,"),
    ] {
        let card = show(&other, "save.go:3", false)?;
        assert!(!card.contains("pending "), "{card}");
    }
    let unnamed = code
        .replace("a, b int, result error", "int, int, error")
        .replace("result = errors.Join(result, close())", "close()");
    let card = show(&unnamed, "save.go:6", false)?;
    assert!(
        card.contains("pending #3 = write() | registered :5+") && !card.contains("pending result"),
        "{card}"
    );
    for other in [
        code.replace("1, /* offset */ 2, write()", "allResults()"),
        code.replace("a, b int, result error", "a int, b, result error"),
    ] {
        let ambiguous = show(&other, "save.go:6", false)?;
        assert!(
            ambiguous.contains("registered :5+") && !ambiguous.contains("pending "),
            "{ambiguous}"
        );
    }
    fs::remove_dir_all(root)
}

#[test]
fn go_return_distinguishes_registered_skipped_and_unresolved_sites() -> io::Result<()> {
    let root = support::exclusive_dir("go-exit")?;
    let code = "package flow\nfunc run(ok bool) {\n defer first()\n if ok { defer second() } else { return }\n return\n}\nfunc first() {}\nfunc second() {}\n";
    let show = |source: &str, name: &str| -> io::Result<String> {
        fs::write(root.join("run.go"), source)?;
        let output = support::command(BINARY, &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let other = show(code, "run.go:4")?;
    assert!(
        other.contains("return unless :4 ok | skipped :4+") && other.contains("| registered :3+"),
        "{other}"
    );
    let joined = show(&code.replace(" else { return }", ""), "run.go:5")?;
    assert!(
        joined.contains("return | unknown :4+") && joined.contains("| registered :3+"),
        "{joined}"
    );
    let moved = show(
        &code.replace("defer second() } else { return", "defer second(); return"),
        "run.go:4",
    )?;
    assert!(
        moved.contains("return if :4 ok | registered :4+") && !moved.contains("skipped"),
        "{moved}"
    );
    let repeated = show(
        &code.replace(
            "if ok { defer second() } else { return }",
            "for { if ok { return }; defer second() }",
        ),
        "run.go:4",
    )?;
    assert!(
        repeated.contains("return in loop if :4 ok | unknown :4+"),
        "{repeated}"
    );
    let ambiguous = show(
        &code.replace("defer second() }", "defer second(); return }"),
        "run.go:4",
    )?;
    assert!(!ambiguous.contains("scope "), "{ambiguous}");
    let closed = code.replace(
        "if ok { defer second() } else { return }",
        "for ok { defer second(); return }",
    );
    let terminal = show(&closed, "run.go:5")?;
    assert!(
        terminal.contains("return | skipped :4+") && terminal.contains(" ends :4+"),
        "{terminal}"
    );
    for jump in ["break", "continue"] {
        let open = show(
            &closed.replace(
                "second(); return",
                &format!("second(); if ok {{ {jump} }}; return"),
            ),
            "run.go:5",
        )?;
        assert!(open.contains("return | unknown :4+"), "{open}");
    }
    fs::remove_dir_all(root)
}

#[test]
fn go_deferred_literal_keeps_the_initializer_and_branch_inside_the_closure() -> io::Result<()> {
    let root = support::exclusive_dir("go-defer-body")?;
    let source = r#"package flow
func run(ok bool) {
    if ok {
        defer func() {
            // Only report a failure.
            if err := closeFile(); err != nil {
                report(err)
            }
            reset()
        }()
    }
}
"#;
    let show = |code: &str| -> io::Result<String> {
        fs::write(root.join("job.go"), code)?;
        let output = support::command(BINARY, &root)
            .args(["show", "job.go::run", "--exact", "-C"])
            .arg(&root)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let first = show(source)?;
    assert!(first.contains("closure to :10 if :3 ok | :6 if err := closeFile(); err != nil { :7 report(err) :8 } :9 reset()"), "{first}");
    let flipped = show(&source.replace("err != nil", "err == nil"))?;
    assert!(
        flipped.contains("err == nil") && !flipped.contains("err != nil"),
        "{flipped}"
    );
    let large = show(&source.replace("report(err)", &"report(err)\n".repeat(80)))?;
    let row = large
        .lines()
        .find(|row| row.starts_with("defer "))
        .unwrap_or_default();
    assert!(
        row.contains("report(err)") && row.ends_with('…') && !row.contains("reset()"),
        "{row}"
    );
    fs::remove_dir_all(root)
}

#[test]
fn go_deferred_calls_follow_registration_and_return_sites() -> io::Result<()> {
    let root = support::exclusive_dir("go-defer")?;
    let file = root.join("run.go");
    let code = "package flow\nfunc run(ok bool) {\n defer first()\n if !ok { return }\n defer second()\n f := func() { defer inner(); return }\n f()\n if ok { defer third() }\n}\nfunc first() { println(\"first\") }\nfunc second() { println(\"second\") }\nfunc third() { println(\"third\") }\nfunc inner() { println(\"inner\") }\n";
    let show = |source: &str, args: &[&str]| -> io::Result<String> {
        fs::write(&file, source)?;
        let output = support::command(BINARY, &root)
            .args(["show", "run.go::run", "-C"])
            .arg(&root)
            .args(args)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let card = show(code, &[])?;
    let calls: Vec<_> = card.lines().filter(|s| s.starts_with("defer ")).collect();
    assert_eq!(calls.len(), 3, "{card}");
    assert!(
        calls[0].contains("third() if :8 ok") && !calls[0].contains("return"),
        "{card}"
    );
    assert!(
        calls[1].contains("second() | earlier return :4+") && calls[1].ends_with("if :4 !ok"),
        "{card}"
    );
    assert!(calls[2].ends_with("first()"), "{card}");
    let flipped = show(&code.replace("if !ok", "if ok"), &["--json", "--exact"])?;
    assert!(
        flipped.contains("if :4 ok") && !flipped.contains("if :4 !ok"),
        "{flipped}"
    );
    let moved = show(
        &code.replace(
            "if !ok { return }\n defer second()",
            "defer second()\n if !ok { return }",
        ),
        &[],
    )?;
    assert!(
        moved.contains("second()\n") && moved.contains("third() if :8 ok | earlier return :5+"),
        "{moved}"
    );
    let repeated = show(
        &code.replace("if ok { defer third()", "for ok { defer third(); break"),
        &[],
    )?;
    assert!(repeated.contains("third() in loop | order?"), "{repeated}");
    let many = code.replace("if !ok { return }", &"if !ok { return }\n".repeat(4));
    let brief = show(&many, &[])?;
    assert!(
        brief.contains("earlier return +1 :5+") && !brief.contains("return :4+"),
        "{brief}"
    );
    let full = show(&many, &["--all"])?;
    assert!(
        full.contains("earlier return :4+") && !full.contains("return +1"),
        "{full}"
    );
    let branch = show(
        &code.replace(
            "if ok { defer third() }",
            "if ok { return } else { defer func() { third() }() }",
        ),
        &[],
    )?;
    assert!(
        branch.contains("closure to :8 unless :8 ok | earlier return :8+"),
        "{branch}"
    );
    let shadow = "package flow\nfunc run(ok bool) {\n f := first\n if f := second; ok { defer f() }\n if ok { f = second }\n defer f()\n { var f = second; defer f() }\n for _, f := range []func(){second} { defer f() }\n f = second\n defer f()\n}\nfunc first() {}\nfunc second() {}\n";
    let scoped = show(shadow, &[])?;
    assert!(scoped.contains("f() if :4 ok | :4 f := second"), "{scoped}");
    assert_eq!(scoped.matches("| :3 f := first").count(), 2, "{scoped}");
    assert_eq!(scoped.matches(" := ").count(), 3, "{scoped}");
    let changed = show(&shadow.replace("f := first", "f := second"), &["--json"])?;
    assert_eq!(changed.matches("| :3 f := second").count(), 2, "{changed}");
    assert!(!changed.contains("f := first"), "{changed}");
    let receiver = "package flow\ntype holder struct { close func() }\nfunc run(input any, ch chan holder) {\n _, h := 0, holder{}\n switch h := input.(type) { case holder: defer h.close() }\n select { case h := <-ch: defer h.close(); default: defer h.close() }\n}\n";
    let cases = show(receiver, &[])?;
    assert_eq!(cases.matches("h.close()").count(), 3, "{cases}");
    assert_eq!(
        cases.matches("| :4 _, h := 0, holder{}").count(),
        1,
        "{cases}"
    );
    assert!(cases.contains("h.close() default | :4"), "{cases}");
    fs::remove_dir_all(root)
}

/// The card names the condition under which a caller runs the symbol; it follows the source.
#[test]
fn callers_name_their_conditions() -> TestResult {
    let root = support::exclusive_dir("conditions")?;
    let source = "package shop\n\nfunc stop() {}\n\nfunc run(ready bool) {\n\t// not ready\n\tif ready {\n\t\tstop()\n\t}\n}\n\nfunc always() { stop() }\n";
    write(&root, &[("go.mod", "module shop\n"), ("shop.go", source)])?;
    let ask = |arguments: &[&str]| -> io::Result<String> {
        let output = support::command(BINARY, &root)
            .args(["show", "shop.go::stop"])
            .args(arguments)
            .arg("-C")
            .arg(&root)
            .output()?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let card = ask(&[])?;
    assert!(card.contains("< run shop.go:8 if ready\n"), "{card}");
    assert!(card.contains("< always :12\n"), "{card}");
    assert!(ask(&["--json"])?.contains("\"when\":\"if ready\""));
    // Another comment changes nothing, another predicate does.
    let file = root.join("shop.go");
    fs::write(&file, source.replace("// not ready", "// ready or not"))?;
    assert_eq!(ask(&[])?, card);
    fs::write(&file, source.replace("if ready", "if !ready"))?;
    assert!(ask(&[])?.contains("< run shop.go:8 if !ready\n"));
    let route = support::command(BINARY, &root)
        .args(["path", "run", "stop", "-C"])
        .arg(&root)
        .output()?;
    let route = String::from_utf8(route.stdout).map_err(io::Error::other)?;
    assert_eq!(route, ". run shop.go:5\n> stop :3 >8 if !ready\n");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// An address is the one that a client writes: it follows the routers over files, and what hangs
/// nowhere says so.
#[test]
fn registered_addresses_follow_their_routers() -> TestResult {
    let root = support::exclusive_dir("registrations")?;
    write(
        &root,
        &[
            (
                "main.js",
                "const express = require('express');\nconst users = require('./users');\nconst { auth } = require('./auth');\nconst app = express();\napp.use('/api/users', auth, users);\napp.get('title');\n",
            ),
            (
                "users.js",
                "const { Router } = require('express');\nconst service = require('./service');\nconst router = Router();\nconst spare = Router();\nrouter.get('/:id', service.show);\nrouter.delete('/:id', async (req, res) => {\n  await service.remove(req.params.id);\n});\nspare.get('/ghost', service.ghost);\nconst cache = new Map();\ncache.get('/:id', service.ghost);\nmodule.exports = router;\n",
            ),
            ("auth.js", "exports.auth = (req, res, next) => next();\n"),
            (
                "service.js",
                "exports.show = (req, res) => {};\nexports.remove = async (id) => id;\nexports.ghost = () => {};\n",
            ),
            (
                "worker.js",
                "const { Worker } = require('bullmq');\nmodule.exports = new Worker('mail', deliver);\nfunction deliver() {}\n",
            ),
            (
                "queue.js",
                "const { Queue } = require('bullmq');\nconst mail = new Queue('mail');\nexports.signup = () => mail.add('welcome', {});\n",
            ),
            (
                "Order.java",
                "package demo;\n@Entity\npublic class Order {\n  @Column\n  String name;\n}\n",
            ),
            (
                "app/controllers/orders_controller.rb",
                "class OrdersController < Base\n  def index\n  end\n\n  private\n\n  def load\n  end\nend\n",
            ),
        ],
    )?;
    let ask = |arguments: &[&str]| -> io::Result<String> {
        let output = support::command(BINARY, &root)
            .args(arguments)
            .arg("-C")
            .arg(&root)
            .output()?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let card = ask(&["show", "service.js::show"])?;
    assert!(card.contains("< GET /api/users/:id users.js:5"), "{card}");
    let card = ask(&["show", "DELETE /api/users/:id"])?;
    for line in [
        "users.js:6-8 op",
        "behind auth",
        "> remove service.js:2",
        "> auth auth.js:1",
    ] {
        assert!(card.contains(line), "{line}: {card}");
    }
    let map = ask(&["map"])?;
    assert!(
        map.contains("GET /ghost no mount found users.js:9"),
        "{map}"
    );
    // A map of the program is no router.
    let card = ask(&["show", "service.js::ghost"])?;
    assert_eq!(card.matches("< GET").count(), 1, "{card}");
    let entries = map.split_once("\nentry\n").map_or("", |(_, rest)| rest);
    let entries = entries.split("\nhubs\n").next().unwrap_or("");
    assert_eq!(
        entries.trim(),
        "app/controllers.OrdersController.index app/controllers/orders_controller.rb:2"
    );
    // Who puts a job into the queue starts its handler.
    let card = ask(&["show", "deliver"])?;
    for line in ["< job mail worker.js:2", "< signup queue.js:3"] {
        assert!(card.contains(line), "{line}: {card}");
    }
    // The mount moves the address of a file that did not change.
    let main = root.join("main.js");
    fs::write(
        &main,
        fs::read_to_string(&main)?.replace("/api/users", "/v2"),
    )?;
    let card = ask(&["show", "service.js::show"])?;
    assert!(card.contains("< GET /v2/:id users.js:5"), "{card}");
    fs::write(
        &main,
        fs::read_to_string(&main)?.replace("auth, users", "auth"),
    )?;
    let card = ask(&["show", "service.js::show"])?;
    assert!(card.contains("< GET /:id users.js:5"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Express takes the ending of a view as it stands and looks in the folder of the application.
#[cfg(feature = "lang-javascript")]
#[test]
fn a_view_with_another_ending_stands_in_the_folder_of_its_application() -> TestResult {
    let root = support::exclusive_dir("views-of-other-engines")?;
    write(
        &root,
        &[
            (
                "app.js",
                "const path = require('path');\nconst express = require('express');\nconst app = express();\napp.set('views', path.join(__dirname, 'pages'));\napp.get('/', (req, res) => { res.render('home.html'); });\napp.get('/old', (req, res) => { res.render('old.html'); });\n",
            ),
            ("pages/home.html", "<p>a</p>\n"),
            ("views/home.html", "<p>b</p>\n"),
            ("views/old.html", "<p>c</p>\n"),
        ],
    )?;
    users_of(
        &root,
        &[
            ("pages/home.html", &["app.js:5"]),
            ("views/home.html", &[]),
            ("views/old.html", &[]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}
