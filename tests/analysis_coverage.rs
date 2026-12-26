//! Incomplete analysis stays visible: answers that rest on absence name the files not analyzed,
//! healthy repositories stay silent and one bad file never costs the other files' answers.

use crate::support;

use std::error::Error;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn Error>>;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

struct Fixture {
    directory: PathBuf,
    root: PathBuf,
    index: PathBuf,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let directory = support::exclusive_dir("analysis-coverage")?;
        let root = directory.join("root");
        fs::create_dir(&root)?;
        Ok(Self {
            index: directory.join("index"),
            directory,
            root,
        })
    }

    fn write(&self, relative: &str, content: &str) -> io::Result<()> {
        fs::write(self.root.join(relative), content)
    }

    fn query(&self, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &self.directory)
            .args(arguments)
            .arg("-C")
            .arg(&self.root)
            .arg("--index-dir")
            .arg(&self.index)
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(0),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

const GOOD: &str = "package main\n\nfunc Lonely() {}\n\nfunc Used() {}\n\nfunc main() { Used() }\n";

#[test]
fn healthy_repository_has_no_coverage_lines() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("go.mod", "module example.com/app\n\ngo 1.23\n")?;
    fixture.write("main.go", GOOD)?;
    for query in [
        vec!["map"],
        vec!["audit"],
        vec!["show", "Lonely"],
        vec!["impact", "Lonely"],
    ] {
        let answer = fixture.query(&query)?;
        assert!(!answer.contains("coverage"), "{query:?}:\n{answer}");
    }
    Ok(())
}

#[test]
fn parse_errors_qualify_absence_but_not_orientation() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("go.mod", "module example.com/app\n\ngo 1.23\n")?;
    fixture.write("main.go", GOOD)?;
    fixture.write("broken.go", "package main\n\nfunc Broken( {\n\tLonely(\n")?;

    let note = "! coverage: 1 of 3 files incomplete (1 parse errors): broken.go; absence unproven";
    let audit = fixture.query(&["audit"])?;
    assert!(audit.starts_with(note), "{audit}");
    // A symbol with a caller claims no absence.
    let show = fixture.query(&["show", "Used"])?;
    assert!(!show.contains("coverage"), "has a caller:\n{show}");
    // No caller found for Lonely: that absence is not proven, the broken file may call it.
    let show = fixture.query(&["show", "Lonely"])?;
    assert!(show.contains("(1 parse errors): broken.go;"), "{show}");
    let map = fixture.query(&["map"])?;
    assert!(!map.contains("coverage"), "{map}");

    let json = fixture.query(&["audit", "--json"])?;
    let first = json.lines().next().unwrap_or_default();
    assert!(first.contains("\"t\":\"note\""), "{first}");
    assert!(first.contains("1 parse errors"), "{first}");
    Ok(())
}

#[test]
fn absence_notes_stay_within_the_language_family_and_filter() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("go.mod", "module example.com/app\n\ngo 1.23\n")?;
    fixture.write("main.go", GOOD)?;
    fixture.write("broken.sh", "#!/bin/bash\nif then fi ((\n")?;
    fixture.write("other.go", "package main\n\nfunc Other( {\n")?;

    // A broken shell script cannot hide a Go caller; the broken Go file can.
    let show = fixture.query(&["show", "Lonely"])?;
    assert!(
        show.contains("! coverage: 1 of 2 files incomplete (1 parse errors): other.go;"),
        "{show}"
    );
    assert!(!show.contains("broken.sh"), "{show}");
    let impact = fixture.query(&["impact", "Lonely"])?;
    assert!(impact.contains("other.go; absence unproven"), "{impact}");
    // A path filter that excludes the broken file also excludes its limitation.
    let filtered = fixture.query(&["audit", "-p", "main.go"])?;
    assert!(!filtered.contains("coverage"), "{filtered}");
    Ok(())
}

#[test]
fn unreadable_source_costs_only_that_file_and_recovers() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("go.mod", "module example.com/app\n\ngo 1.23\n")?;
    fixture.write("main.go", GOOD)?;
    fixture.write("locked.go", "package main\n\nfunc Hidden() { Lonely() }\n")?;
    let locked = fixture.root.join("locked.go");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;

    let found = fixture.query(&["find", "Used"])?;
    assert!(found.contains("main.go"), "{found}");
    // Severe enough for orientation, and the absent caller of Lonely is not proven absent.
    let map = fixture.query(&["map"])?;
    assert!(
        map.contains("! coverage: 1 of 3 files incomplete (1 unreadable): locked.go;"),
        "{map}"
    );
    let show = fixture.query(&["show", "Lonely"])?;
    assert!(show.contains("(1 unreadable): locked.go;"), "{show}");

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644))?;
    let map = fixture.query(&["map"])?;
    assert!(!map.contains("coverage"), "{map}");
    let show = fixture.query(&["show", "Lonely"])?;
    assert!(show.contains("Hidden"), "caller after recovery:\n{show}");
    assert!(!show.contains("coverage"), "{show}");
    Ok(())
}

#[test]
fn coverage_note_lists_at_most_three_paths_most_severe_first_within_budget() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("go.mod", "module example.com/app\n\ngo 1.23\n")?;
    fixture.write("main.go", GOOD)?;
    for name in ["a", "b", "c", "d", "e"] {
        fixture.write(&format!("{name}.go"), "package main\n\nfunc Broken( {\n")?;
    }
    let locked = fixture.root.join("z.go");
    fs::write(&locked, "package main\n")?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;

    let audit = fixture.query(&["audit"])?;
    let expected = "! coverage: 6 of 8 files incomplete (1 unreadable, 5 parse errors): z.go a.go b.go +3; absence unproven\n";
    assert!(audit.starts_with(expected), "{audit}");
    assert_eq!(audit, fixture.query(&["audit"])?, "deterministic");
    let tiny = fixture.query(&["audit", "-b", "10"])?;
    assert!(tiny.len() <= 30, "budget of 10 tokens:\n{tiny}");

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644))?;
    Ok(())
}

#[test]
fn hiding_a_reference_never_proves_absence() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "api.go",
        "package app\nfunc Start() {}\nfunc OnlyTest() {}\n",
    )?;
    fixture.write("use.go", "package app\nfunc use() { Start() }\n")?;
    fixture.write(
        "api_test.go",
        "package app\nimport \"testing\"\nfunc TestStart(t *testing.T) { OnlyTest() }\n",
    )?;
    fixture.write(
        "lib.rs",
        "pub struct Entry;\nimpl Entry { fn rank(&self) -> u8 { 1 } }\nfn inspect(value: &Option<Entry>) -> u8 { value.as_ref().map(|e| e.rank()).unwrap_or(0) }\n",
    )?;
    for format in [&[][..], &["--json"][..]] {
        for (name, flags, caller) in [
            ("Start", &["-p", "api.go"][..], "use.go"),
            ("OnlyTest", &["--no-tests"][..], "api_test.go"),
            ("rank", &["--exact"][..], "inspect"),
        ] {
            for verb in ["show", "impact"] {
                let mut args = vec![verb, name];
                args.extend_from_slice(format);
                let full = fixture.query(&args)?;
                assert!(full.contains(caller) && !full.contains("omitted"), "{full}");
                args.extend_from_slice(flags);
                let hidden = fixture.query(&args)?;
                assert!(hidden.contains("incoming edges omitted"), "{hidden}");
                assert!(
                    !hidden.contains(caller) && !hidden.contains("no indexed"),
                    "{hidden}"
                );
                args.extend(["-b", "8"]);
                let tiny = fixture.query(&args)?;
                assert!(tiny.len() <= 24 && tiny.contains("more"), "{tiny}");
            }
        }
        let mut multi = vec!["impact", "Start", "OnlyTest", "-p", "api.go"];
        multi.extend_from_slice(format);
        let hidden = fixture.query(&multi)?;
        assert!(hidden.contains("incoming edges omitted"), "{hidden}");
    }
    fixture.write("use.go", "package app\nfunc use() { OnlyTest() }\n")?;
    let isolated = fixture.query(&["impact", "Start"])?;
    assert!(isolated.contains("no indexed incoming edges"), "{isolated}");
    fs::remove_file(fixture.root.join("use.go"))?;
    let tests = fixture.query(&["impact", "OnlyTest"])?;
    assert!(
        tests.contains("TestStart") && !tests.contains("use.go"),
        "{tests}"
    );
    Ok(())
}

#[test]
fn audit_scopes_drift_sites_without_losing_their_counterparts() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(".env.example", "BOUND=1\nORPHAN=1\nWRAPPED=1\n")?;
    fixture.write(
        "wrapper.go",
        "package main\nfunc load(config map[string]string) string { return config[\"WRAPPED\"] }\n",
    )?;
    fixture.write(
        "main.go",
        "package main\nimport \"os\"\nfunc main() {\n os.Getenv(\"BOUND\")\n os.Getenv(\"NEEDED\")\n}\n",
    )?;
    for format in [&[][..], &["--json"][..]] {
        for (path, expected, excluded) in [
            ("main.go", "NEEDED", "ORPHAN"),
            (".env.example", "ORPHAN", "NEEDED"),
        ] {
            let mut args = vec!["audit", "-p", path];
            args.extend_from_slice(format);
            let answer = fixture.query(&args)?;
            assert!(answer.contains(expected), "{answer}");
            assert!(
                !answer.contains(excluded)
                    && !answer.contains("BOUND")
                    && !answer.contains("WRAPPED"),
                "{answer}"
            );
        }
    }
    fixture.write(".env.example", "BOUND=1\nNEEDED=1\n")?;
    let refreshed = fixture.query(&["audit", "-p", "main.go"])?;
    assert!(!refreshed.contains("drift"), "{refreshed}");
    Ok(())
}

#[test]
fn shallow_history_counts_only_changes_with_a_visible_parent() -> TestResult {
    let fixture = Fixture::new()?;
    let origin = fixture.directory.join("origin");
    fs::create_dir(&origin)?;
    let git = |root: &std::path::Path, args: &[&str]| -> io::Result<()> {
        let output = support::command("git", &fixture.directory)
            .arg("-C")
            .arg(root)
            .args(["-c", "user.email=t@t", "-c", "user.name=test"])
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ));
        }
        Ok(())
    };
    git(&origin, &["init", "-q"])?;
    fs::write(origin.join("still.go"), "package p\nfunc Stable() {}\n")?;
    for version in 1..=4 {
        for name in ["Left", "Right"] {
            fs::write(
                origin.join(format!("{name}.go")),
                format!("package p\nfunc {name}() int {{ return {version} }}\n"),
            )?;
        }
        git(&origin, &["add", "."])?;
        git(&origin, &["commit", "-qm", "change"])?;
    }
    git(
        &fixture.directory,
        &["clone", "-q", "--no-local", "--depth=1", "origin", "root"],
    )?;
    let one = fixture.query(&["audit"])?;
    assert!(one.contains("shallow"), "{one}");
    assert!(!one.contains("hotspots"), "{one}");
    git(&fixture.root, &["fetch", "-q", "--deepen=2"])?;
    let three = fixture.query(&["audit", "--json"])?;
    assert!(
        three.contains("shallow") && three.contains("\"commits\":2"),
        "{three}"
    );
    assert!(
        !three.contains("\"commits\":1") && !three.contains("coupling"),
        "{three}"
    );
    git(&fixture.root, &["fetch", "-q", "--unshallow"])?;
    let full = fixture.query(&["audit"])?;
    assert!(!full.contains("shallow"), "{full}");
    let detail = fixture.query(&["audit", "--all"])?;
    assert!(detail.contains("without an indexed link"), "{detail}");
    assert!(
        full.contains("still.go 1 commits") && full.contains("Left.go Right.go 4"),
        "{full}"
    );
    Ok(())
}

#[test]
fn audit_counts_omitted_findings_once_even_without_history() -> TestResult {
    let fixture = Fixture::new()?;
    let init = support::command("git", &fixture.directory)
        .args(["init", "-q"])
        .arg(&fixture.root)
        .output()?;
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let settings = (0..18)
        .map(|i| format!("ORPHAN_{i:02}=1\n"))
        .collect::<String>();
    fixture.write(".env.example", &settings)?;
    for (json, budget) in [(false, "60"), (true, "180")] {
        let mut args = vec!["audit"];
        if json {
            args.push("--json");
        }
        let full = fixture.query(&args)?;
        assert_eq!(full.matches("ORPHAN_").count(), 15, "{full}");
        let mut all = args.clone();
        all.extend(["--all", "-b", "2000"]);
        let inventory = fixture.query(&all)?;
        assert_eq!(inventory.matches("ORPHAN_").count(), 18, "{inventory}");
        assert!(
            inventory.contains("ORPHAN_17") && !inventory.contains("more"),
            "{inventory}"
        );
        assert!(
            full.contains(if json { "\"n\":3}" } else { "+3 more" }),
            "{full}"
        );
        args.extend(["-b", budget]);
        let cut = fixture.query(&args)?;
        assert!(cut.contains("git unavailable"), "{cut}");
        let shown = cut.matches("ORPHAN_").count();
        assert!((1..15).contains(&shown), "{cut}");
        let missing = 18 - shown;
        let footer = if json {
            format!("{{\"t\":\"more\",\"n\":{missing}}}\n")
        } else {
            format!("+{missing} more\n")
        };
        assert!(cut.ends_with(&footer), "{cut}");
        args.pop();
        args.push("10");
        let tiny = fixture.query(&args)?;
        assert_eq!(tiny, if json { "{\"t\":\"more\"}\n" } else { "+\n" });
    }
    Ok(())
}

#[test]
fn audit_checks_generated_page_anchors_against_source_headings() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "Guide.md",
        "[valid](faq.html#where-e-g-now)\n[broken](faq.html#where-e-g-later)\n",
    )?;
    fixture.write(
        "faq.rst",
        "Where (e.g. now)?\n=================\n\nUse the tool.\n",
    )?;
    let args = ["audit", "--all", "-p", "Guide.md"];
    let audit = fixture.query(&args)?;
    assert!(
        audit.contains("where-e-g-later") && !audit.contains("where-e-g-now"),
        "{audit}"
    );
    fixture.write("faq.rst", "Where (e.g. later)?\n===================\n")?;
    let swapped = fixture.query(&args)?;
    assert!(
        !swapped.contains("where-e-g-later") && swapped.contains("where-e-g-now"),
        "{swapped}"
    );
    Ok(())
}

#[test]
fn audit_respects_deliberately_unreferenced_rust_items() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("link.rs", "#[expect(unused, reason = \"link dependency\")]\nfn link_dependency() {}\n#[allow(unused_variables)]\nfn lost_helper() {}\n")?;
    let audit = fixture.query(&["audit"])?;
    assert!(
        audit.contains("lost_helper") && !audit.contains("link_dependency"),
        "{audit}"
    );
    Ok(())
}

#[test]
fn audit_checks_export_calls_in_documented_examples() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "client.js",
        "export function connectClient() {}\nexport function unusedClient() {}\n",
    )?;
    fixture.write(
        "README.md",
        "Migrate away from unusedClient.\n\n```js\nconst app = connectClient();\n```\n",
    )?;
    let args = ["audit", "-p", "client.js"];
    let audit = fixture.query(&args)?;
    assert!(
        audit.contains("unusedClient") && !audit.contains("connectClient"),
        "{audit}"
    );
    fixture.write("README.md", "Migrate away from connectClient.\n")?;
    let removed = fixture.query(&args)?;
    assert!(removed.contains("connectClient"), "{removed}");
    Ok(())
}

#[test]
fn audit_checks_swift_synthesis_against_the_owning_type() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("Model.swift", "struct Model: Codable {\n  var key: Int\n  enum CodingKeys: String, CodingKey { case key }\n}\n@resultBuilder\nstruct Builder {\n  static func buildBlock(_ values: Int...) -> Int { values.count }\n  static func buildUnused() -> Int { 42 }\n}\nstruct Plain {\n  static func buildBlock() {}\n  enum CodingKeys { case spare }\n}\n")?;
    let audit = fixture.query(&["audit"])?;
    assert!(
        audit.contains("Builder.buildUnused")
            && audit.contains("Plain.buildBlock")
            && audit.contains("Plain.CodingKeys"),
        "{audit}"
    );
    assert!(
        !audit.contains("Builder.buildBlock") && !audit.contains("Model.CodingKeys"),
        "{audit}"
    );
    Ok(())
}

#[test]
fn audit_checks_qualified_swift_calls_beyond_the_declaration_folder() -> TestResult {
    let fixture = Fixture::new()?;
    fs::create_dir(fixture.root.join("Adapters"))?;
    fixture.write("Adapters/Registration.swift", "protocol Plugin: ExternalPlugin {}\nextension Plugin {\n  static func stale() {}\n  fileprivate static func unusedLocal() {}\n  static func validate() {}\n}\n")?;
    fixture.write(
        "Boot.swift",
        "func start(_ type: Plugin.Type) { type.validate() }\n",
    )?;
    let audit = fixture.query(&["audit", "-p", "Adapters/"])?;
    assert!(
        audit.contains("stale") && audit.contains("unusedLocal") && !audit.contains("validate"),
        "{audit}"
    );
    Ok(())
}

#[test]
fn audit_checks_the_resolved_owner_of_an_extension() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("Plugin.swift", "import PackagePlugin\nprotocol Generator: CommandPlugin {}\nextension Generator {\n  func performCommand(context: PluginContext, arguments: [String]) async throws {}\n  private func discarded() {}\n}\nstruct Plain {}\nextension Plain {\n  func orphan() {}\n}\n")?;
    let audit = fixture.query(&["audit"])?;
    assert!(
        audit.contains("discarded") && audit.contains("orphan"),
        "{audit}"
    );
    assert!(!audit.contains("performCommand"), "{audit}");
    Ok(())
}

#[test]
fn audit_checks_generated_reflection_and_plugin_settings_outside_scope() -> TestResult {
    let fixture = Fixture::new()?;
    let source = "def _generated_hook(): pass\ndef _configured_hook(): pass\ndef _only_test(): pass\ndef _orphan(): pass\n";
    let registry = "# @generated\nimport hooks\ngetattr(hooks, '_generated_hook')()\n";
    let settings = r#"{"plugin":"hooks._configured_hook"}"#;
    let test = "import hooks\ndef test_run(): hooks._only_test()\n";
    let populate = |target: &Fixture| -> io::Result<()> {
        target.write("hooks.py", source)?;
        target.write("registry.py", registry)?;
        target.write("plugins.json", settings)?;
        target.write("test_hooks.py", test)
    };
    populate(&fixture)?;
    let args = ["audit", "--no-tests", "-p", "hooks.py"];
    let initial = fixture.query(&args)?;
    assert!(
        initial.contains("_orphan") && !initial.contains("_only_test"),
        "{initial}"
    );
    assert!(
        !initial.contains("_configured_hook") && !initial.contains("_generated_hook"),
        "{initial}"
    );
    fixture.write("plugins.json", "{}")?;
    fixture.write("registry.py", "# @generated\n")?;
    let removed = fixture.query(&args)?;
    assert!(
        removed.contains("_generated_hook") && removed.contains("_configured_hook"),
        "{removed}"
    );
    fixture.write("plugins.json", settings)?;
    fixture.write("registry.py", registry)?;
    let fresh = Fixture::new()?;
    populate(&fresh)?;
    assert_eq!(fixture.query(&args)?, initial);
    assert_eq!(fresh.query(&args)?, initial);
    Ok(())
}

#[test]
fn audit_checks_blade_icon_registration_and_keeps_unrelated_assets() -> TestResult {
    let fixture = Fixture::new()?;
    for folder in ["config", "icons", "elsewhere"] {
        fs::create_dir(fixture.root.join(folder))?;
    }
    for asset in ["icons/edit", "icons/save", "icons/news", "elsewhere/edit"] {
        fixture.write(&format!("{asset}.svg"), "<svg/>")?;
    }
    fixture.write(
        "config/blade-icons.php",
        "<?php return [\n'sets' => [\n'default' => [\n'path' => 'icons',\n'prefix' => 'tool',\n],\n],\n];\n",
    )?;
    let template = "<x-tool-edit />\n<livewire:editor buttonIcon=\"save\" />\n<x-other-news />\n";
    fixture.write("menu.blade.php", template)?;
    let full = fixture.query(&["audit", "--all"])?;
    assert!(
        full.contains("icons/news.svg") && full.contains("elsewhere/edit.svg"),
        "{full}"
    );
    assert!(
        !full.contains("icons/edit.svg") && !full.contains("icons/save.svg"),
        "{full}"
    );
    let args = ["audit", "--json", "-p", "icons/"];
    let scoped = fixture.query(&args)?;
    assert!(
        scoped.contains("icons/news.svg") && !scoped.contains("icons/edit.svg"),
        "{scoped}"
    );
    fixture.write("menu.blade.php", "<x-other-edit />\n")?;
    let removed = fixture.query(&args)?;
    assert!(
        removed.contains("icons/edit.svg") && removed.contains("icons/save.svg"),
        "{removed}"
    );
    fixture.write("menu.blade.php", template)?;
    assert_eq!(fixture.query(&args)?, scoped);
    Ok(())
}

#[test]
fn audit_disambiguates_identical_asset_names_before_filtering() -> TestResult {
    let fixture = Fixture::new()?;
    for folder in ["used", "other"] {
        fs::create_dir(fixture.root.join(folder))?;
        fixture.write(&format!("{folder}/logo.svg"), "<svg/>")?;
    }
    fixture.write("index.html", "<img src=\"used/logo.svg\">\n")?;
    for args in [vec!["audit"], vec!["audit", "--json", "-p", "other/"]] {
        let audit = fixture.query(&args)?;
        assert!(
            audit.contains("other/logo.svg") && !audit.contains("used/logo.svg"),
            "{audit}"
        );
    }
    Ok(())
}

#[test]
fn audit_separates_file_references_from_symbol_uses() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("types.ts", "type PublicOnly = number;\ntype Input = string;\nexport type { PublicOnly, Input };\nfunction read(value: Input) { return value; }\n")?;
    let text = fixture.query(&["audit", "--all"])?;
    assert!(
        text.contains("types.ts:1 ref:3") && text.contains("types.ts:2 used:4"),
        "{text}"
    );
    let json = fixture.query(&["audit", "--all", "--json"])?;
    assert!(
        json.contains("\"ref_line\":3") && json.contains("\"use_line\":4"),
        "{json}"
    );
    Ok(())
}

#[test]
fn audit_explains_local_use_and_the_external_boundary() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "module.ts",
        "export function consume() {\n  helper();\n}\nexport function helper() {}\n",
    )?;
    for json in [false, true] {
        let mut args = vec!["audit", "--all", "-p", "module.ts"];
        if json {
            args.push("--json");
        }
        let audit = fixture.query(&args)?;
        assert!(audit.contains("external clients"), "{audit}");
        let witness = if json {
            "\"use_line\":2"
        } else {
            "module.ts:4 used:2"
        };
        assert!(audit.contains(witness), "{audit}");
    }
    Ok(())
}

#[test]
fn audit_keeps_private_orphans_beside_anonymous_overrides() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "plugin.php",
        "<?php\n$plugin = new class extends ExternalPlugin {\n    protected function onLoad() {}\n    private function forgotten() {}\n};\nclass Local {\n    protected function redundant() {}\n}\n",
    )?;
    let audit = fixture.query(&["audit"])?;
    assert!(
        audit.contains("forgotten") && audit.contains("redundant"),
        "{audit}"
    );
    assert!(!audit.contains("onLoad"), "{audit}");
    Ok(())
}

#[test]
fn audit_distinguishes_local_functions_from_exports() -> TestResult {
    for (path, name) in [("entry.js", "buildPath"), ("entry.tsx", "abortHandler")] {
        let fixture = Fixture::new()?;
        fixture.write(path, &format!(
            "export default function run() {{\n  function {name}() {{}}\n  {name}();\n  helper();\n}}\nexport function helper() {{}}\n"
        ))?;
        let audit = fixture.query(&["audit", "-p", path])?;
        assert!(
            audit.contains("own-file") && audit.contains("helper"),
            "{audit}"
        );
        assert!(!audit.contains(name), "{audit}");
    }
    Ok(())
}

#[test]
fn audit_protects_benchmarks_but_not_ordinary_macro_functions() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "work.rs",
        "macro_rules! measure { ($name:ident) => { #[bench] fn $name(b: &mut test::Bencher) {} }; }\nmeasure!(registered);\nmacro_rules! declare { ($name:ident) => { fn $name() {} }; }\ndeclare!(orphan);\n",
    )?;
    let audit = fixture.query(&["audit"])?;
    assert!(
        audit.contains("orphan") && !audit.contains("registered"),
        "{audit}"
    );
    Ok(())
}

#[test]
fn audit_checks_hidden_declarations_and_unresolved_export_names() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("tsconfig.json", r#"{"include":["**/*.ts"]}"#)?;
    fixture.write("a.ts", "interface Shared { left: string }\nfunction consumeShared(value: Shared): number { return value.right; }\n")?;
    fixture.write("b.ts", "interface Shared { right: number }\n")?;
    fixture.write("left.ts", "export function pick() {return 1}\n")?;
    fixture.write("right.ts", "export function pick() {return 2}\n")?;
    fixture.write("caller.ts", "export function invoke() {return pick()}\n")?;
    for format in [&[][..], &["--json"][..]] {
        let mut args = vec!["audit"];
        args.extend_from_slice(format);
        let all = fixture.query(&args)?;
        assert!(all.contains("invoke") && !all.contains("pick"), "{all}");
        args.extend(["-p", "b.ts"]);
        let part = fixture.query(&args)?;
        assert!(!part.contains("Shared"), "{part}");
        args[0] = "show";
        args.push("Shared");
        let card = fixture.query(&args)?;
        assert!(
            card.contains("incoming edges omitted") && !card.contains("a.ts"),
            "{card}"
        );
    }
    Ok(())
}

#[test]
fn empty_search_and_mixed_language_impact_report_incomplete_inputs() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "entry.cs",
        "namespace App { public class Service { public void Run() {} } }\n",
    )?;
    fixture.write("client.vb", "Module Broken\nSub Bad(\nEnd Module\n")?;
    fixture.write("lib.py", "def helper(): return 0\n")?;
    fixture.write("other.go", "package app\nfunc Broken( {\n")?;
    for args in [
        vec!["show", "Run"],
        vec!["impact", "helper", "Run", "--json"],
    ] {
        let answer = fixture.query(&args)?;
        assert!(!answer.contains("other.go"), "{answer}");
        assert!(
            answer.contains("client.vb") && answer.contains("absence unproven"),
            "{answer}"
        );
    }
    for format in [&[][..], &["--json"][..]] {
        let output = support::command(BINARY, &fixture.directory)
            .args(["find", "MissingZeta"])
            .args(format)
            .arg("-C")
            .arg(&fixture.root)
            .arg("--index-dir")
            .arg(&fixture.index)
            .output()?;
        assert_eq!(output.status.code(), Some(4));
        let miss = String::from_utf8(output.stderr)?;
        assert!(
            miss.contains("client.vb") && miss.contains("parse errors"),
            "{miss}"
        );
    }
    Ok(())
}

#[test]
fn yaml_alias_is_unsupported_syntax_and_recovers_on_expansion() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "jobs.yml",
        "jobs:\n  test: &step\n    runs-on: ubuntu-latest\n  replay: *step\n",
    )?;
    for args in [vec!["map"], vec!["audit", "--json"]] {
        let note = fixture.query(&args)?;
        assert!(
            note.contains("1 unsupported syntax") && !note.contains("no grammar"),
            "{note}"
        );
    }
    fixture.write(
        "jobs.yml",
        "jobs:\n  test:\n    runs-on: ubuntu-latest\n  replay:\n    runs-on: ubuntu-latest\n",
    )?;
    let expanded = fixture.query(&["map"])?;
    assert!(!expanded.contains("coverage"), "{expanded}");
    Ok(())
}
