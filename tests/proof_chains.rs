//! `find` shows the edges that join its leading hits when no hit leads clearly.

use crate::support;

use std::error::Error;
use std::fs;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

fn fixture() -> Result<std::path::PathBuf, Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains")?;
    fs::write(
        root.join("entry.py"),
        "from worker import process_order\n\ndef handle_order(order):\n    return process_order(order)\n",
    )?;
    fs::write(
        root.join("worker.py"),
        "def process_order(order):\n    return store_order(order)\n\ndef store_order(order):\n    return order\n",
    )?;
    fs::write(
        root.join("other.py"),
        "def order_summary(order):\n    return order\n\ndef order_total(order):\n    return order\n",
    )?;
    Ok(root)
}

fn find(root: &std::path::Path, extra: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args([
            "find", "order", "handle", "process", "store", "summary", "-C",
        ])
        .arg(root)
        .args(extra)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn leading_hits_show_their_source_located_connections() -> Result<(), Box<dyn Error>> {
    let root = fixture()?;
    let text = find(&root, &[])?;
    let chain = text
        .lines()
        .find(|line| line.starts_with("~ "))
        .ok_or_else(|| format!("no chain: {text}"))?;
    assert_eq!(
        chain, "~ handle_order entry.py:3 >4 process_order worker.py:1 >2 store_order :4",
        "{text}"
    );
    assert!(!text.contains("order_total >"), "{text}");
    assert_eq!(text, find(&root, &[])?, "repeat runs are byte-identical");

    let json = find(&root, &["--json"])?;
    let record = json
        .lines()
        .find(|line| line.contains("\"t\":\"chain\""))
        .ok_or_else(|| format!("no chain record: {json}"))?;
    assert!(
        record.contains("worker.py:1 process_order site 4 exact"),
        "{record}"
    );

    let tight = find(&root, &["-b", "20"])?;
    assert!(tight.len() <= 60, "{tight}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Two routes of one length: the one without a guess is shown although the other stands first.
#[test]
fn a_chain_prefers_the_route_without_a_guess() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-certainty")?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.23\n")?;
    fs::write(
        root.join("app.go"),
        "package app\n\ntype Store interface{ Put() }\n\ntype Disk struct{}\n\nfunc (Disk) Put() {}\n\nfunc guess(s Store) { s.Put() }\n\nfunc sure() { Disk{}.Put() }\n\nfunc Handle() {\n\tguess(Disk{})\n\tsure()\n}\n",
    )?;
    let output = support::command(BINARY, &root)
        .args(["find", "Handle", "Disk.Put", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("~ Handle app.go:13 >15 sure :11 >11 Disk.Put :7\n"),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn chains_cross_from_configuration_to_scripts() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-artifacts")?;
    fs::create_dir_all(root.join(".github/workflows"))?;
    fs::write(
        root.join(".github/workflows/lint.yml"),
        "name: ci\non: push\njobs:\n  lint:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: npm run lint\n",
    )?;
    fs::write(
        root.join("package.json"),
        "{\n  \"name\": \"x\",\n  \"scripts\": {\n    \"lint\": \"eslint .\"\n  }\n}\n",
    )?;
    let output = support::command(BINARY, &root)
        .args(["find", "lint", "script", "workflow", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.lines().any(|line| line.starts_with("~ ")
            && line.contains(".github/workflows/lint.yml")
            && line.contains("package.json")),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

fn path(root: &std::path::Path, from: &str, to: &str) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["path", from, to, "-C"])
        .arg(root)
        .output()?;
    Ok(String::from_utf8(output.stdout)?)
}

/// A preview in `find` stops after some nodes and three steps; `path` finds what lies behind.
#[test]
fn path_reaches_what_the_preview_of_find_leaves_out() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-limits")?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.23\n")?;
    let write = |callees: usize| -> std::io::Result<()> {
        let mut source = String::from("package app\n\nfunc openIngress() {\n");
        for index in 0..callees {
            source.push_str(&format!("\tstep{index}()\n"));
        }
        source.push_str("\tcloseEgress()\n}\n\n");
        for index in 0..callees {
            source.push_str(&format!("func step{index}() {{}}\n"));
        }
        source.push_str("func closeEgress() {}\n");
        fs::write(root.join("app.go"), source)
    };
    let find = || -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["find", "openIngress", "closeEgress", "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    let previews = |text: &str| {
        text.lines()
            .any(|line| line.starts_with("~ openIngress") && line.contains(" closeEgress "))
    };
    // The start counts as visited: the 512th node is the last one a preview sees.
    for (callees, previewed) in [(509, true), (510, true), (511, false), (512, false)] {
        write(callees)?;
        let text = find()?;
        assert_eq!(previews(&text), previewed, "{callees}: {text}");
        assert!(!text.contains("no path"), "{text}");
        let site = callees + 4;
        assert!(
            path(&root, "openIngress", "closeEgress")?.contains(&format!(" >{site}\n")),
            "{callees}"
        );
    }
    fs::write(
        root.join("app.go"),
        "package app\n\nfunc openIngress() { a() }\n\nfunc a() { b() }\n\nfunc b() { c() }\n\nfunc c() { closeEgress() }\n\nfunc closeEgress() {}\n",
    )?;
    assert!(!previews(&find()?), "four steps are no preview");
    assert_eq!(
        path(&root, "openIngress", "closeEgress")?,
        ". openIngress app.go:3\n> a :5 >3\n> b :7 >5\n> c :9 >7\n> closeEgress :11 >9\n"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The shortest dependency path is no proof of a run: its conditions stand beside each other.
#[test]
fn a_path_shows_conditions_that_exclude_each_other() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-guards")?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.23\n")?;
    let short = "func Start(on bool) {\n\tif on {\n\t\tshort(on)\n\t}\n\tlong()\n}\n\nfunc short(on bool) {\n\tif !on {\n\t\tEffect()\n\t}\n}\n\n";
    let rest = "func long() { longer() }\n\nfunc longer() { Effect() }\n\nfunc Effect() {}\n";
    fs::write(root.join("app.go"), format!("package app\n\n{short}{rest}"))?;
    assert_eq!(
        path(&root, "Start", "Effect")?,
        ". Start app.go:3\n> short :10 >5 if on\n> Effect :20 >12 if !on\n"
    );
    // The longer route stays reachable step by step, and becomes the answer without the short one.
    assert_eq!(
        path(&root, "Start", "longer")? + &path(&root, "longer", "Effect")?,
        ". Start app.go:3\n> long :16 >7\n> longer :18 >16\n. longer app.go:18\n> Effect :20 >18\n"
    );
    fs::write(
        root.join("app.go"),
        format!(
            "package app\n\n{}{rest}",
            short.replace("\t\tEffect()\n", "")
        ),
    )?;
    assert_eq!(
        path(&root, "Start", "Effect")?,
        ". Start app.go:3\n> long :15 >7\n> longer :17 >15\n> Effect :19 >17\n"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Is a check the only way to the effect? A second entry that skips it is the answer.
#[test]
fn a_path_around_a_check_names_the_bypass() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-bypass")?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.23\n")?;
    let guarded = "package app\n\nfunc Handle() {\n\tcheck()\n}\n\nfunc check() { store() }\n\nfunc store() {}\n\nfunc Import() {\n}\n\nfunc apart() {}\n";
    fs::write(root.join("app.go"), guarded)?;
    let ask = |from: &str, to: &str| -> Result<(Option<i32>, String), Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["path", from, to, "--without", "check", "-C"])
            .arg(&root)
            .output()?;
        let text = String::from_utf8(output.stdout)? + &String::from_utf8(output.stderr)?;
        Ok((output.status.code(), text))
    };
    let (code, text) = ask("Handle", "store")?;
    assert_eq!(code, Some(4), "{text}");
    assert!(
        text.contains("no path from 'Handle' to 'store' without 'check'"),
        "{text}"
    );
    // Without any route the check is not what stands in between.
    let (code, text) = ask("Handle", "apart")?;
    assert_eq!(code, Some(4), "{text}");
    assert!(
        text.contains("no path from 'Handle' to 'apart'\n"),
        "{text}"
    );
    fs::write(
        root.join("app.go"),
        guarded
            .replace(
                "\tcheck()\n",
                "\tcheck()\n\tif cached {\n\t\tImport()\n\t}\n",
            )
            .replace("func Import() {\n}", "func Import() { store() }"),
    )?;
    let (code, text) = ask("Handle", "store")?;
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        text,
        ". Handle app.go:3\n> Import :14 >6 if cached\n> store :12 >14\n"
    );
    // An entry into a cycle that holds the check still passes it, until a member goes its own way.
    let cycle = guarded
        .replace(
            "func check() { store() }",
            "func check() { helper(); store() }",
        )
        .replace(
            "func Import() {\n}",
            "func Import() { helper() }\n\nfunc helper() { check() }",
        );
    fs::write(root.join("app.go"), &cycle)?;
    assert_eq!(ask("Import", "store")?.0, Some(4));
    fs::write(
        root.join("app.go"),
        cycle.replace(
            "func helper() { check() }",
            "func helper() { check(); store() }",
        ),
    )?;
    let (_, text) = ask("Import", "store")?;
    assert_eq!(
        text,
        ". Import app.go:11\n> helper :13 >11\n> store :9 >13\n"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A condition is named only if every line that reaches the callee stands behind it, and each
/// dependent names the change that reaches it.
#[test]
fn dependents_name_their_line_condition_and_cause() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-impact")?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.23\n")?;
    fs::write(
        root.join("app.go"),
        "package app\n\nfunc one() {}\n\nfunc two() {}\n\nfunc guarded(on bool) {\n\tif on {\n\t\tone()\n\t}\n}\n\nfunc always(on bool) {\n\tif on {\n\t\tone()\n\t}\n\tone()\n}\n\nfunc other() { two() }\n\nfunc top() { guarded(true) }\n",
    )?;
    let impact = |names: &[&str]| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .arg("impact")
            .args(names)
            .arg("-C")
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    let one = impact(&["one"])?;
    for line in [
        "< 1 guarded app.go:7 >9 if on\n",
        "< 1 always :13 >15\n",
        "< 2 top :22 >22 guarded\n",
    ] {
        assert!(one.contains(line), "{line}: {one}");
    }
    let both = impact(&["one", "two"])?;
    for line in [" >9 one if on\n", " >15 one\n", "other :20 >20 two\n"] {
        assert!(both.contains(line), "{line}: {both}");
    }
    let json = impact(&["one", "two", "--json"])?;
    assert!(
        json.contains("\"site\":9,\"kind\":\"calls\",\"via\":\"one\",\"when\":\"if on\""),
        "{json}"
    );
    assert!(path(&root, "guarded", "one")?.ends_with(" >9 if on\n"));
    assert!(path(&root, "always", "one")?.ends_with(" >15,17\n"));
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A module that is loaded late and work handed to a goroutine are ways around a check too.
#[test]
fn a_bypass_can_load_late_or_run_beside() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-late")?;
    fs::write(root.join("package.json"), "{\"type\":\"module\"}\n")?;
    fs::write(
        root.join("store.js"),
        "export function save() { return 1 }\n",
    )?;
    fs::write(
        root.join("app.js"),
        "import { save } from './store.js'\nexport function check(x) { if (x) save() }\nexport async function handle(x) {\n  check(x)\n}\nexport async function late() {\n  const { save } = await import('./store.js')\n  save()\n}\n",
    )?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.23\n")?;
    fs::write(
        root.join("app.go"),
        "package app\n\nfunc Guard() { Write() }\n\nfunc Write() {}\n\nfunc Serve() {\n\tGuard()\n\tgo work()\n}\n\nfunc work() { Write() }\n",
    )?;
    let around = |from: &str, to: &str, check: &str| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["path", from, to, "--without", check, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    assert_eq!(around("handle", "save", "check")?, "");
    assert_eq!(
        around("late", "save", "check")?,
        ". late app.js:6\n> save store.js:1 >8\n"
    );
    assert_eq!(
        around("Serve", "Write", "Guard")?,
        ". Serve app.go:7\n> work :12 >9 go\n> Write :5 >12\n"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Tests say what they do with a symbol; weakening the assertion changes the word.
#[test]
fn tests_say_what_they_check() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-checks")?;
    fs::write(
        root.join("shop.py"),
        "def total(items):\n    return sum(items)\n",
    )?;
    let source = "import pytest\n\nfrom shop import total\n\n\ndef test_value():\n    found = total([1])\n    assert found == 1\n\n\ndef test_fails():\n    with pytest.raises(TypeError):\n        total(None)\n\n\ndef test_runs():\n    total([])\n\n\ndef test_helper():\n    compare(total([1]))\n    assert True\n";
    fs::write(root.join("test_shop.py"), source)?;
    let ask = |json: bool| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["show", "total", "-C"])
            .arg(&root)
            .args(json.then_some("--json"))
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    let text = ask(false)?;
    for line in [
        "t test_value test_shop.py:7 checks result:8\n",
        "t test_fails :13 expects error:12\n",
        "t test_runs :17\n",
        "t test_helper :21\n",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert!(ask(true)?.contains("\"check\":\"result\",\"check_line\":8"));
    fs::write(
        root.join("test_shop.py"),
        source.replace("    assert found == 1\n", "    print(found)\n"),
    )?;
    let text = ask(false)?;
    assert!(text.contains("t test_value test_shop.py:7\n"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Which caller loses the error? The word follows an edit of the caller.
#[test]
fn callers_say_what_they_do_with_a_failure() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-failures")?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.23\n")?;
    let source = "package app\n\nfunc save(a int) error { return nil }\n\nfunc loses(on bool) {\n\tif on {\n\t\t_ = save(1)\n\t}\n}\n\nfunc passes() error {\n\tif err := save(1); err != nil {\n\t\treturn err\n\t}\n\treturn nil\n}\n\nfunc handles() {\n\tif err := save(1); err != nil {\n\t\tprintln(err)\n\t}\n}\n\nfunc both() error {\n\t_ = save(1)\n\treturn save(2)\n}\n";
    fs::write(root.join("app.go"), source)?;
    let ask = |args: &[&str]| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(args)
            .arg("-C")
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    let text = ask(&["show", "save"])?;
    for line in [
        "< loses app.go:7 if on, ignores error\n",
        "< passes :12 returns slot\n",
        "< handles :19 handles error\n",
        "< both :25,26\n",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert!(ask(&["impact", "save"])?.contains(" >7 if on, ignores error\n"));
    assert!(path(&root, "loses", "save")?.ends_with(" >7 if on, ignores error\n"));
    fs::write(
        root.join("app.go"),
        source.replace("println(err)", "return"),
    )?;
    let text = ask(&["show", "save"])?;
    assert!(text.contains("< handles :19 handles error\n"), "{text}");
    fs::write(
        root.join("app.go"),
        source.replace("println(err)", "panic(err)"),
    )?;
    let text = ask(&["show", "save"])?;
    assert!(text.contains("< handles :19 exits on error\n"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A log inside the guard and an actual return can coexist.
#[test]
fn go_routes_distinguish_logging_from_the_returned_slot() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("go-error-routes")?;
    fs::write(root.join("go.mod"), "module example.com/flow\n\ngo 1.23\n")?;
    let source = "package flow\n\nimport \"errors\"\n\nfunc read(ok bool) (int, error) {\n    if !ok {\n        return 0, errors.New(\"bad\")\n    }\n    return 7, nil\n}\n\nfunc forward(ok bool) (int, error) {\n    return read(ok)\n}\n\nfunc logged(ok bool) (int, error) {\n    n, err := forward(ok)\n    if err != nil {\n        println(err.Error())\n    }\n    return n, err\n}\n\nfunc masked(ok bool) (int, error) {\n    n, err := forward(ok)\n    if err != nil {\n        println(err.Error())\n    }\n    return n, nil\n}\n\nfunc mixed(ok bool) (int, error) {\n    if ok {\n        return forward(ok)\n    }\n    _, _ = forward(ok)\n    return 0, nil\n}\n\nfunc replaced(ok bool) (int, error) {\n    n, err := forward(ok)\n    if err != nil {\n        err = errors.New(\"other\")\n    }\n    return n, err\n}\n";
    fs::write(root.join("flow.go"), source)?;
    let route = path(&root, "logged", "read")?;
    assert!(
        route.contains(">17 returns slot\n") && route.contains(">13 returns call\n"),
        "{route}"
    );
    let masked = path(&root, "masked", "forward")?;
    assert!(masked.contains(">25 handles error\n"), "{masked}");
    let replaced = path(&root, "replaced", "forward")?;
    assert!(
        replaced.contains(">41")
            && !replaced.contains("handles error")
            && !replaced.contains("returns slot"),
        "{replaced}"
    );
    let mixed = path(&root, "mixed", "forward")?;
    assert!(
        mixed.contains(">34,36\n")
            && !mixed.contains("returns call")
            && !mixed.contains("ignores error"),
        "{mixed}"
    );
    let changed = source.replacen("return n, err", "return n, nil", 1);
    fs::write(root.join("flow.go"), changed)?;
    let updated = path(&root, "logged", "read")?;
    assert!(
        updated.contains(">17 handles error\n") && updated.contains(">13 returns call\n"),
        "{updated}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// What code outside of the root can call is no dead code, and an export that its own file uses is
/// only a needless export.
#[test]
fn audit_keeps_what_a_framework_can_call() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-audit")?;
    fs::write(
        root.join("Stats.php"),
        "<?php\nnamespace App;\n\nuse Filament\\Widget;\n\nclass Stats extends Widget\n{\n    protected function getStats(): array { return []; }\n    private function lost(): array { return []; }\n}\n\nclass Own\n{\n    use Outside;\n    protected function rules(): array { return []; }\n}\n\nclass Alone\n{\n    protected function gone(): array { return []; }\n}\n",
    )?;
    fs::write(
        root.join("a.ts"),
        "export function used() { return inner() }\nexport function inner() { return 1 }\nexport function never() { return 2 }\ndeclare module 'x' {\n  interface Vars { a: string }\n}\ninterface Lost { a: string }\n",
    )?;
    fs::write(root.join("b.ts"), "import { used } from './a'\nused()\n")?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# 1.0\n\nRemoved `App.oldName()`.\n",
    )?;
    fs::write(root.join("README.md"), "# App\n\nCall `App.oldName()`.\n")?;
    let output = support::command(BINARY, &root)
        .args(["audit", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    for name in ["Stats.lost", "Alone.gone", "a.Lost"] {
        assert!(text.contains(name), "{name}: {text}");
    }
    for name in ["getStats", "rules", "Vars", "CHANGELOG"] {
        assert!(!text.contains(name), "{name}: {text}");
    }
    assert!(
        text.contains("unused\na.never a.ts:3\nown-file\na.inner a.ts:2\n"),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// What the text of the project uses is no finding: a string, a member of an object, a decorated
/// function, an image in a page, a setting with a default or one that a script sets.
#[test]
fn audit_reads_the_text_before_it_accuses() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("proof-chains-audit-text")?;
    for (path, text) in [
        (
            "Call.php",
            "<?php\nclass Call\n{\n    private function named() { return 1; }\n    // lost()\n    private function lost() { return 2; }\n    function run() { return array_map([$this, 'named'], []); }\n}\n",
        ),
        (
            "conf.js",
            "export default {\n  plugin: {\n    onVisit(node) { return node },\n  },\n}\n",
        ),
        (
            "tasks.py",
            "import registry\n\n@registry.task\ndef sent():\n    return 1\n\ndef unsent():\n    return 2\n",
        ),
        ("img/used.png", "x"),
        ("img/lost.png", "x"),
        (
            "README.md",
            "# App\n\n![a](https://example.com/raw/main/img/used.png)\n\n[^1]: see gone.md\n\nRun `src/gone.py`.\n",
        ),
        (
            "src/a.py",
            "import os\nA = os.getenv('WITH_DEFAULT', '1')\nB = os.getenv('SET_BY_SCRIPT')\nC = os.getenv('MISSING_ONE')\nD = os.getenv('HOME')\nE = os.getenv('KNOWN')\n",
        ),
        ("run.sh", "#!/bin/sh\nSET_BY_SCRIPT=1 python src/a.py\n"),
        (".env.example", "KNOWN=1\n"),
        (
            "docker-compose.yml",
            "services:\n  db:\n    image: postgres\n    environment:\n      POSTGRES_DB: app\n  web:\n    build: .\n    environment:\n      NEVER_READ: app\n",
        ),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().ok_or("no folder")?)?;
        fs::write(path, text)?;
    }
    let output = support::command(BINARY, &root)
        .args(["audit", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    for name in [
        "Call.lost",
        "tasks.unsent",
        "img/lost.png",
        "src/gone.py",
        "read MISSING_ONE",
        "defined NEVER_READ",
    ] {
        assert!(text.contains(name), "{name}: {text}");
    }
    for name in [
        "Call.named",
        "onVisit",
        "tasks.sent",
        "used.png",
        "gone.md",
        "WITH_DEFAULT",
        "SET_BY_SCRIPT",
        "HOME",
        "POSTGRES_DB",
        "KNOWN",
    ] {
        assert!(!text.contains(name), "{name}: {text}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
