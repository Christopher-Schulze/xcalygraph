//! False facts and false absences found by source review, one reproduction each.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn grouped_go_fields_keep_source_order() -> TestResult {
    use std::fmt::Write as _;

    let root = support::exclusive_dir("grouped-go-fields")?;
    let mut source = String::from("package store\n");
    for record in 0..16 {
        writeln!(
            source,
            "type Record{record} struct {{\nA, B, C, D, E, F int\nWhole int\n}}"
        )?;
    }
    write(&root, &[("records.go", source.as_bytes())])?;
    for record in 0..16 {
        let answer = query(&root, &["show", &format!("Record{record}")])?;
        assert!(
            answer.lines().any(|line| line == "f A,B,C,D,E,F,Whole"),
            "{answer}"
        );
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

fn write(root: &Path, files: &[(&str, &[u8])]) -> TestResult {
    for (path, content) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }
    Ok(())
}

fn query(root: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(args)
        .arg("-C")
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn an_export_alias_finds_its_declaration() -> TestResult {
    let root = support::exclusive_dir("export-alias")?;
    write(
        &root,
        &[(
            "a.ts",
            b"function hidden() { return 1; }\nexport { hidden as Public };\n",
        )],
    )?;
    let text = query(&root, &["show", "Public"])?;
    assert!(
        text.contains("fn hidden") || text.contains("hidden"),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn exported_aliases_report_ambiguity_and_respect_file_qualification() -> TestResult {
    let root = support::exclusive_dir("export-alias-ambiguity")?;
    write(
        &root,
        &[
            (
                "a.ts",
                b"function first() {}\nexport { first as Shared };\n",
            ),
            (
                "b.ts",
                b"function second() {}\nexport { second as Shared };\n",
            ),
        ],
    )?;
    let ambiguous = support::command(BINARY, &root)
        .args(["show", "Shared", "-C"])
        .arg(&root)
        .output()?;
    let candidates = String::from_utf8(ambiguous.stdout)?;
    assert_eq!(ambiguous.status.code(), Some(3), "{candidates}");
    assert!(
        candidates.contains("first") && candidates.contains("second"),
        "{candidates}"
    );
    let first = query(&root, &["show", "a.ts::Shared"])?;
    assert!(
        first.contains("first") && !first.contains("second"),
        "{first}"
    );
    let second = query(&root, &["show", "Shared", "-p", "b.ts"])?;
    assert!(
        second.contains("second") && !second.contains("first"),
        "{second}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn damage_to_the_index_never_reads_as_a_missing_export_alias() -> TestResult {
    let work = support::exclusive_dir("export-alias-damaged")?;
    let root = work.join("source");
    let index = work.join("index");
    fs::create_dir(&root)?;
    write(
        &root,
        &[(
            "a.ts",
            b"function first() {}\nexport { first as Shared };\n",
        )],
    )?;
    let run = |args: &[&str]| {
        support::command(BINARY, &work)
            .args(args)
            .arg("-C")
            .arg(&root)
            .arg("--index-dir")
            .arg(&index)
            .output()
    };
    assert!(run(&["index"])?.status.success());
    let store = fs::read_dir(&index)?.next().ok_or("missing index")??.path();
    let shard = xxhash_rust::xxh3::xxh3_64(b"a.ts") % 64;
    // The image holds the exported names, so the facts are not asked.
    fs::write(store.join(format!("facts/{shard:02}")), b"corrupt")?;
    let output = run(&["show", "Shared", "--read-only"])?;
    assert!(String::from_utf8(output.stdout)?.contains("first"));
    let image = store.join("derived");
    let mut bytes = fs::read(&image)?;
    for byte in bytes.iter_mut().skip(64) {
        *byte ^= 0x55;
    }
    fs::write(&image, bytes)?;
    let output = run(&["show", "Shared", "--read-only"])?;
    assert!(!output.status.success());
    assert_ne!(output.status.code(), Some(4));
    fs::remove_dir_all(work)?;
    Ok(())
}

const SHADOW: &[u8] = b"<script>\nclass Outer { run() { return 1 } }\nclass Inner { run() { return 2 } }\nfunction check() { const value = new Outer(); { const value = new Inner(); value.run(); } value.run(); }\n</script>";

#[test]
fn html_scripts_keep_block_scopes() -> TestResult {
    let root = support::exclusive_dir("html-scope")?;
    write(&root, &[("page.html", SHADOW)])?;
    let text = query(&root, &["show", "check"])?;
    assert!(text.contains("Outer.run"), "{text}");
    assert!(text.contains("Inner.run"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_lossy_html_script_proves_no_receiver() -> TestResult {
    let root = support::exclusive_dir("html-lossy")?;
    let mut page = vec![0xff];
    page.extend_from_slice(SHADOW);
    write(&root, &[("page.html", &page)])?;
    let json = query(&root, &["show", "check", "--json"])?;
    assert!(
        !json
            .lines()
            .any(|line| line.contains("run") && line.contains("\"conf\":\"exact\"")),
        "{json}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A key of a configuration file names the code that spells it, whatever loads the file.
#[test]
fn a_configuration_key_names_the_code_that_spells_it() -> TestResult {
    let root = support::exclusive_dir("config-spelled")?;
    write(
        &root,
        &[
            (
                "src/main/resources/application.yml",
                b"server:\n  portNumber: 1\nclient:\n  portNumber: 2\n",
            ),
            (
                "src/main/Conf.java",
                b"package a;\npublic class Conf {\n  @Value(\"${server.portNumber:80}\") int port;\n}\n",
            ),
            (
                "appsettings.json",
                b"{\n  \"Mail\": { \"HostName\": \"x\", \"UserName\": \"y\" }\n}\n",
            ),
            (
                "Start.cs",
                b"class Start {\n  string Host(IConfiguration c) { return c[\"Mail:HostName\"]; }\n}\n",
            ),
            (
                "tests/StartTest.cs",
                b"class StartTest {\n  void Test(IConfiguration c) { c[\"Mail:UserName\"] = \"z\"; }\n}\n",
            ),
            ("py/settings.toml", b"[app]\nretryCount = 3\n"),
            (
                "py/load.py",
                b"def load(data, on):\n    if on:\n        return data[\"app\"][\"retryCount\"]\n",
            ),
        ],
    )?;
    for (key, expected) in [
        (
            "server.portNumber",
            "<definition src/main/resources/application.yml:2 <read? src/main/Conf.java:3 default -write",
        ),
        ("client.portNumber", ".yml:4 -read"),
        (
            "Mail.HostName",
            "<definition appsettings.json:2 <read? Start.cs:2 -write",
        ),
        ("Mail.UserName", "<definition appsettings.json:2 -read"),
        (
            "app.retryCount",
            "<definition py/settings.toml:2 <read? py/load.py:3 if on -write",
        ),
    ] {
        let text = query(&root, &["find", key])?;
        assert!(text.contains(expected), "{key}: {text}");
        let exact = query(&root, &["find", key, "--exact"])?;
        assert!(!exact.contains("<read"), "{key}: {exact}");
    }
    // The key moves to another section: the old reading finds nothing any more.
    write(&root, &[("py/settings.toml", b"[tool]\nretryCount = 3\n")])?;
    let text = query(&root, &["find", "tool.retryCount"])?;
    assert!(
        text.contains("<definition py/settings.toml:2 -read"),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `env('NAME')` of Laravel reads what `.env.example` defines.
#[test]
fn the_env_helper_of_php_reads_a_setting() -> TestResult {
    let root = support::exclusive_dir("env-php")?;
    write(
        &root,
        &[
            (".env.example", b"APP_DEBUG=true\nOTHER_KEY=1\n"),
            (
                "config/app.php",
                b"<?php\n\nreturn [\n    'debug' => (bool) env('APP_DEBUG', false),\n    'other' => $app->env('OTHER_KEY'),\n];\n",
            ),
        ],
    )?;
    let text = query(&root, &["find", "APP_DEBUG"])?;
    assert!(
        text.contains("~ APP_DEBUG <definition? .env.example:1 <read config/app.php:4 default "),
        "{text}"
    );
    let text = query(&root, &["find", "OTHER_KEY"])?;
    assert!(text.contains(".env.example:2 -read"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Two settings of one decision and a word that is none: the order of the words does not matter,
/// and the condition of the read says which setting wins.
#[test]
fn settings_name_the_condition_that_decides_between_them() -> TestResult {
    let root = support::exclusive_dir("env-precedence")?;
    let reader: &[u8] = b"import os\n\ndef load(trust):\n    if trust:\n        if os.environ.get(\"CERT_FILE\"):  # first\n            return 1\n        elif os.environ.get(\"CERT_DIR\"):\n            return 2\n    return 0\n";
    write(
        &root,
        &[
            ("cfg.py", reader),
            (
                "more.py",
                b"import os\n\nDIR = os.environ.get(\"CERT_DIR\")\nMODE = os.environ.get(\"CERT_MODE\", \"strict\")\n",
            ),
            ("README.md", b"# TOOLX\n\n## CERT_DIR\n\nThe directory.\n"),
        ],
    )?;
    let bundles = |words: &[&str]| -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let text = query(&root, &[&["find"], words].concat())?;
        let lines = text.lines().filter(|line| line.contains(" <read "));
        Ok(lines.map(str::to_owned).collect())
    };
    let file = "~ CERT_FILE -definition <read cfg.py:5 if trust ";
    let dir = "~ CERT_DIR -definition <read cfg.py:7 +1 files if trust, else of os.environ.get(\"CERT_FILE\") ";
    for words in [
        ["TOOLX", "CERT_FILE", "CERT_DIR"],
        ["TOOLX", "CERT_DIR", "CERT_FILE"],
        ["CERT_FILE", "TOOLX", "CERT_DIR"],
        ["CERT_DIR", "TOOLX", "CERT_FILE"],
        ["CERT_FILE", "CERT_DIR", "TOOLX"],
        ["CERT_DIR", "CERT_FILE", "TOOLX"],
    ] {
        let found = bundles(&words)?;
        assert_eq!(found.len(), 2, "{words:?}: {found:?}");
        for expected in [file, dir] {
            assert!(
                found.iter().any(|line| line.starts_with(expected)),
                "{words:?}: {found:?}"
            );
        }
    }
    let json = query(&root, &["find", "CERT_FILE", "CERT_DIR", "--json"])?;
    assert!(
        json.contains("\"more_files\":1,\"when\":\"if trust, else of"),
        "{json}"
    );
    // A value for the missing setting is named as such and never shown.
    let mode = bundles(&["CERT_MODE"])?;
    assert!(
        mode[0].starts_with("~ CERT_MODE -definition <read more.py:4 default -write"),
        "{mode:?}"
    );
    // Without the setting in front, the other one decides alone.
    let alone = String::from_utf8(reader.to_vec())?.replace(
        "        if os.environ.get(\"CERT_FILE\"):  # first\n            return 1\n        elif",
        "        if",
    );
    write(&root, &[("cfg.py", alone.as_bytes())])?;
    let found = bundles(&["CERT_DIR", "CERT_FILE"])?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("~ CERT_DIR ") && !found[0].contains("else of"),
        "{found:?}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_named_environment_variable_shows_its_reader_test_and_document() -> TestResult {
    let root = support::exclusive_dir("env-star")?;
    write(
        &root,
        &[
            (
                "cfg.py",
                b"import os\n\ndef load():\n    return os.environ.get(\"APP_TOKEN\")\n",
            ),
            (
                "tests/test_cfg.py",
                b"from cfg import load\n\ndef test_load():\n    load()\n",
            ),
            (
                "docs/env.md",
                b"# Variables\n\n## APP_TOKEN\n\nThe token.\n",
            ),
            (
                "other.py",
                b"import os\n\ndef bare():\n    return os.environ.get(\"LONE_VALUE\")\n",
            ),
        ],
    )?;
    let text = query(&root, &["find", "APP_TOKEN", "token"])?;
    let star = text.lines().next().unwrap_or_default();
    assert!(
        star.starts_with("~ APP_TOKEN ") && star.contains("<read cfg.py:4"),
        "{text}"
    );
    assert!(star.contains("<t tests/test_cfg.py:4"), "{text}");
    assert!(star.contains("<doc? docs/env.md:3"), "{text}");
    let text = query(&root, &["find", "LONE_VALUE"])?;
    assert!(
        text.lines().next().unwrap_or_default().ends_with("-doc -t"),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn environment_documents_require_a_whole_identifier_and_obey_filters() -> TestResult {
    let root = support::exclusive_dir("env-star-document-filter")?;
    write(
        &root,
        &[
            (
                "cfg.py",
                b"import os\ndef load():\n    return os.environ.get('APP_TOKEN')\n",
            ),
            ("docs/a.md", b"# NOT_APP_TOKEN\n"),
            ("docs/b.md", b"# APP_TOKEN settings\n"),
        ],
    )?;
    let text = query(&root, &["find", "APP_TOKEN"])?;
    let star = text.lines().next().unwrap_or_default();
    assert!(star.contains("<doc? docs/b.md:1"), "{text}");
    assert!(!star.contains("docs/a.md"), "{text}");
    for filter in [["-p", "cfg.py"], ["-l", "python"], ["-k", "fn"]] {
        let text = query(&root, &["find", "APP_TOKEN", filter[0], filter[1]])?;
        let star = text.lines().next().unwrap_or_default();
        assert!(star.contains("-doc") && !star.contains("<doc"), "{text}");
    }
    let exact = query(&root, &["find", "APP_TOKEN", "--exact"])?;
    let star = exact.lines().next().unwrap_or_default();
    assert!(star.contains("-doc") && !star.contains("<doc?"), "{exact}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn named_evidence_connects_definition_reader_test_and_document_in_both_formats() -> TestResult {
    let root = support::exclusive_dir("evidence-bundle")?;
    write(
        &root,
        &[
            (
                ".env.example",
                b"APP_TOKEN=example\nUNRELATED_SETTING=elsewhere\n",
            ),
            (
                "cfg.py",
                b"import os\n\ndef read_setting():\n    return os.environ.get(\"APP_TOKEN\")\n\ndef create_context():\n    return read_setting()\n",
            ),
            (
                "tests/test_cfg.py",
                b"from cfg import create_context\n\ndef test_context():\n    assert create_context()\n",
            ),
            (
                "docs/env.md",
                b"# Settings\n\nUse `APP_TOKEN` to authenticate.\n",
            ),
            ("a.json", br#"{"server":{"port":8010,"host":"local"},"APP_TOKEN":"not an environment definition"}"#),
            ("b.json", br#"{"server":{"port":8020}}"#),
        ],
    )?;
    let text = query(&root, &["find", "APP_TOKEN"])?;
    let bundle = text.lines().next().unwrap_or_default();
    for role in [
        "<definition? .env.example:1",
        "<read cfg.py:4",
        "<t2 tests/test_cfg.py:4",
        "<via create_context cfg.py:7",
        "<doc? docs/env.md:3",
    ] {
        assert!(bundle.contains(role), "{text}");
    }
    let json = query(&root, &["find", "APP_TOKEN", "--json"])?;
    let bundle = json.lines().next().unwrap_or_default();
    assert!(
        bundle.starts_with("{\"t\":\"evidence\",\"name\":\"APP_TOKEN\""),
        "{json}"
    );
    for role in [
        "\"role\":\"definition\",\"path\":\".env.example\",\"line\":1",
        "\"role\":\"read\",\"path\":\"cfg.py\",\"line\":4",
        "\"role\":\"test\",\"relation\":\"t2\",\"path\":\"tests/test_cfg.py\",\"line\":4",
        "\"role\":\"document\",\"relation\":\"doc\",\"path\":\"docs/env.md\",\"line\":3,\"confidence\":\"inferred\"",
    ] {
        assert!(bundle.contains(role), "{json}");
    }
    assert_eq!(json, query(&root, &["find", "APP_TOKEN", "--json"])?);
    let exact = query(&root, &["find", "APP_TOKEN", "--exact", "--no-tests"])?;
    let bundle = exact.lines().next().unwrap_or_default();
    assert!(
        bundle.contains("<read cfg.py:4")
            && bundle.contains("-definition")
            && bundle.contains("-doc -t"),
        "{exact}"
    );
    let config = query(&root, &["find", "server.host", "--exact"])?;
    assert!(
        config.starts_with("~ server.host <definition a.json:1 -read"),
        "{config}"
    );
    let ambiguous = query(&root, &["find", "server.port"])?;
    assert!(!ambiguous.starts_with("~ server.port"), "{ambiguous}");
    let filtered = query(&root, &["find", "server.port", "-p", "b.json"])?;
    assert!(
        filtered.starts_with("~ server.port <definition b.json:1 -read"),
        "{filtered}"
    );
    let unrelated = query(&root, &["find", "UNRELATED_SETTING"])?;
    assert!(unrelated.contains("definition"), "{unrelated}");
    assert!(
        unrelated.contains("-read") && unrelated.contains("-doc"),
        "{unrelated}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn environment_stars_fit_the_entire_answer_budget() -> TestResult {
    let root = support::exclusive_dir("env-star-budget")?;
    write(
        &root,
        &[(
            "config\\escaped.py",
            b"import os\ndef load():\n    return os.environ.get('APP_TOKEN')\n",
        )],
    )?;
    let full = query(&root, &["find", "APP_TOKEN", "-b", "600"])?;
    assert!(full.contains("<read config\\\\escaped.py:3"), "{full}");
    for budget in [1usize, 2, 3, 10, 20, 40, 100, 600] {
        let mut args = vec!["find", "APP_TOKEN", "APP_TOKEN", "-b"];
        let limit = budget.to_string();
        args.push(&limit);
        let text = query(&root, &args)?;
        assert!(text.len() <= budget * 3, "budget {budget}: {text:?}");
        assert!(
            text.lines()
                .filter(|line| line.starts_with("~ APP_TOKEN "))
                .count()
                <= 1,
            "{text}"
        );
        if text.contains("<read") {
            assert!(text.contains("config\\\\escaped.py:3"), "{text}");
        }
        args.push("--json");
        let json = query(&root, &args)?;
        assert!(json.len() <= budget * 3, "budget {budget}: {json:?}");
        for record in json
            .lines()
            .filter(|line| line.starts_with("{\"t\":\"evidence\""))
        {
            assert!(
                record.contains(r#""path":"config\\escaped.py","line":3"#) && record.ends_with('}'),
                "{record}"
            );
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_documented_environment_variable_reports_absence_without_a_fixture_read() -> TestResult {
    let root = support::exclusive_dir("env-star-documented-absence")?;
    write(
        &root,
        &[
            (
                "tests/keylog.py",
                b"import os\nos.environ['SSLKEYLOGFILE'] = '/tmp/test-keylog'\n",
            ),
            (
                "docs/env.md",
                b"# Environment\n\nUse `SSLKEYLOGFILE` only for TLS debugging.\n",
            ),
            (
                "docs/config.md",
                b"# Config\n\nSet `server.host` in the example.\n",
            ),
        ],
    )?;
    let text = query(&root, &["find", "SSLKEYLOGFILE"])?;
    let star = text.lines().next().unwrap_or_default();
    assert!(star.contains("<doc? docs/env.md:3"), "{text}");
    assert!(star.contains("-read"), "{text}");
    assert!(!star.contains("<read"), "{text}");
    let json = query(&root, &["find", "SSLKEYLOGFILE", "--json"])?;
    let bundle = json.lines().next().unwrap_or_default();
    assert!(
        bundle.contains("\"role\":\"document\",\"relation\":\"doc\""),
        "{json}"
    );
    assert!(
        bundle.contains("\"unavailable\":[\"definition\",\"read\",\"write\",\"test\"]"),
        "{json}"
    );
    let exact = query(&root, &["find", "SSLKEYLOGFILE", "--exact"])?;
    assert!(!exact.contains("-read"), "{exact}");
    let dotted = query(&root, &["find", "server.host"])?;
    assert!(!dotted.starts_with("~ server.host "), "{dotted}");
    assert!(!dotted.contains("-read"), "{dotted}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn environment_bundle_joins_setup_with_the_test_that_reaches_the_reader() -> TestResult {
    let root = support::exclusive_dir("environment-suite-setup")?;
    write(
        &root,
        &[
            (
                "service.js",
                b"function readMode() { return process.env.APP_MODE; }\nfunction initialize() { return readMode(); }\nmodule.exports = function build() { return initialize(); };\n",
            ),
            (
                "test/service.js",
                b"var build = require('../service');\n\
                  describe('unrelated', function () {\n\
                    before(() => { process.env.APP_MODE = 'unrelated'; });\n\
                    it('never reaches the reader', () => {});\n\
                  });\n\
                  describe('cleanup only', function () {\n\
                    after(() => { process.env.APP_MODE = 'cleanup'; });\n\
                    it('does not run setup', () => { build(); });\n\
                  });\n\
                  describe('matching', function () {\n\
                    before(() => { process.env.APP_MODE = 'selected'; });\n\
                    it('runs matching setup', () => { build(); });\n\
                  });\n\
                  describe('local hook', function () {\n\
                    const before = callback => callback;\n\
                    before(() => { process.env.SHADOW_MODE = 'not setup'; });\n\
                    it('calls a local hook', () => { build(); });\n\
                  });\n",
            ),
            ("test/support/env.js", b"process.env.APP_MODE = 'bootstrap';\n"),
            (
                "test/local.js",
                b"function it(title, fn) { return fn(); }\nit('not a framework test', () => {});\n",
            ),
            (
                "shadow.js",
                b"function local(process) { return process.env.SHADOW_MODE; }\nfunction actual() { return process.env.REAL_MODE; }\n",
            ),
        ],
    )?;
    let text = query(&root, &["find", "APP_MODE"])?;
    let bundle = text.lines().next().unwrap_or_default();
    assert!(bundle.contains("<read service.js:1"), "{text}");
    assert!(bundle.contains("<write test/service.js:11"), "{text}");
    assert!(bundle.contains("<t3? test/service.js:12"), "{text}");
    assert!(bundle.contains("<via build service.js:3"), "{text}");
    assert!(bundle.contains("<via service.js:2"), "{text}");
    let json = query(&root, &["find", "APP_MODE", "--json"])?;
    let bundle = json.lines().next().unwrap_or_default();
    assert!(
        bundle.contains(r#""role":"write","path":"test/service.js","line":11"#),
        "{json}"
    );
    assert!(
        bundle.contains(r#""path":"test/service.js","line":12,"confidence":"inferred""#),
        "{json}"
    );
    assert!(
        bundle.contains(r#""reader_call_path":"service.js","reader_call_line":2"#),
        "{json}"
    );
    let exact = query(&root, &["find", "APP_MODE", "--exact"])?;
    let bundle = exact.lines().next().unwrap_or_default();
    assert!(
        bundle.contains("-write") && !bundle.contains("<t3?"),
        "{exact}"
    );
    let shadow = query(&root, &["find", "SHADOW_MODE"])?;
    assert!(!shadow.starts_with("~ SHADOW_MODE "), "{shadow}");
    let real = query(&root, &["find", "REAL_MODE"])?;
    assert!(real.contains("<read shadow.js:2"), "{real}");
    let local = query(&root, &["show", "test/local.js", "--json"])?;
    assert!(!local.contains("not a framework test"), "{local}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn environment_star_marks_an_inferred_test_relation() -> TestResult {
    let root = support::exclusive_dir("env-star-inferred-test")?;
    write(
        &root,
        &[
            (
                "service.js",
                b"function Service() {}\nService.prototype.render = function render() { return process.env.INFERRED_KEY; };\nmodule.exports = Service;\n",
            ),
            (
                "tests/service.test.js",
                b"var Service = require('../service');\nfunction test_read(unknown) { unknown.render(); }\n",
            ),
        ],
    )?;
    let text = query(&root, &["find", "INFERRED_KEY"])?;
    let star = text.lines().next().unwrap_or_default();
    assert!(star.contains("<t? tests/service.test.js:2"), "{text}");
    let exact = query(&root, &["find", "INFERRED_KEY", "--exact"])?;
    assert!(
        !exact.lines().next().unwrap_or_default().contains("<t?"),
        "{exact}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn destructured_exports_resolve_to_each_apps_own_binding() -> TestResult {
    let root = support::exclusive_dir("destructured-exports")?;
    write(
        &root,
        &[
            ("app-a/auth.ts", b"export const { useUser, useLogin } = makeAuth();\n"),
            ("app-b/auth.ts", b"export const { useUser, useLogin } = makeAuth();\n"),
            (
                "app-a/main.ts",
                b"import { useUser, useLogin as login } from './auth';\nexport function entryA() { return useUser() + login(); }\nexport function shadow(useUser: () => void) { useUser(); }\n",
            ),
            (
                "app-b/main.ts",
                b"import { useUser } from './auth';\nexport function entryB() { return useUser(); }\n",
            ),
            ("other.ts", b"export function useUser() {}\n"),
        ],
    )?;
    let first = query(&root, &["show", "entryA", "--exact"])?;
    assert!(first.contains("> useUser app-a/auth.ts:1"), "{first}");
    assert!(first.contains("> useLogin :1"), "{first}");
    assert!(
        !first.contains("app-b/auth.ts") && !first.contains("other.ts"),
        "{first}"
    );
    let second = query(&root, &["show", "entryB", "--exact"])?;
    assert!(second.contains("> useUser app-b/auth.ts:1"), "{second}");
    assert!(
        !second.contains("app-a/auth.ts") && !second.contains("other.ts"),
        "{second}"
    );
    let shadow = query(&root, &["show", "shadow", "--exact"])?;
    assert!(!shadow.contains("> useUser "), "{shadow}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `path` reaches a type of another module that shares its name with the owner of the method.
#[test]
fn a_method_reaches_the_foreign_type_named_like_its_owner() -> TestResult {
    for (label, files) in [
        (
            "python",
            [
                (
                    "a.py",
                    "from b import Store as Base\n\n\nclass Store:\n    def load(self) -> Base:\n        return None\n",
                ),
                ("b.py", "class Store:\n    pass\n"),
            ],
        ),
        (
            "java",
            [
                (
                    "a/Store.java",
                    "package a;\n\nclass Store {\n    b.Store load() { return null; }\n}\n",
                ),
                ("b/Store.java", "package b;\n\npublic class Store {}\n"),
            ],
        ),
    ] {
        let root = support::exclusive_dir(&format!("foreign-namesake-{label}"))?;
        write(
            &root,
            &files.map(|(path, content)| (path, content.as_bytes())),
        )?;
        let answer = query(&root, &["path", "a.Store.load", "b.Store"])?;
        assert!(answer.contains("> Store b"), "{label}: {answer}");
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
