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
