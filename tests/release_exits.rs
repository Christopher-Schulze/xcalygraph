//! Exits that leave a locally acquired resource unreleased. Every finding has a twin that
//! differs in one release, receiver or test and must not show it.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

type TestResult = Result<(), Box<dyn Error>>;

fn show(root: &Path, name: &str, flags: &[&str]) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), root)
        .args(["show", name, "-b", "3000", "-C"])
        .arg(root)
        .args(flags)
        .output()?;
    if !output.status.success() {
        return Err(format!("{output:?}").into());
    }
    let text = String::from_utf8(output.stdout)?;
    let rows = text
        .lines()
        .filter(|line| line.starts_with("release ") || line.contains("\"t\":\"release\""));
    Ok(rows.map(str::to_owned).collect())
}

/// `release` lines of `show NAME` for one source file.
fn rows(
    file: &str,
    source: &str,
    name: &str,
    flags: &[&str],
) -> Result<Vec<String>, Box<dyn Error>> {
    let root = support::exclusive_dir("release-exits")?;
    fs::write(root.join(file), source)?;
    let rows = show(&root, name, flags)?;
    fs::remove_dir_all(root)?;
    Ok(rows)
}

fn go(body: &str, flags: &[&str]) -> Result<Vec<String>, Box<dyn Error>> {
    let source = format!("package app\n\nfunc run(p string) (*os.File, error) {{\n{body}}}\n");
    rows("app.go", &source, "run", flags)
}

/// Every piece in the one row, or no row at all for an empty expectation.
fn expect(rows: &[String], pieces: &[&str]) -> TestResult {
    let fits = match rows {
        [] => pieces.is_empty(),
        [row] => !pieces.is_empty() && pieces.iter().all(|piece| row.contains(piece)),
        _ => false,
    };
    if fits {
        return Ok(());
    }
    Err(format!("expected {pieces:?}, got {rows:?}").into())
}

const OPEN: &str = "\tf, err := os.Open(p)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n";

#[test]
fn go_exit_before_the_release_is_open_and_its_repair_is_not() -> TestResult {
    let leak = format!(
        "{OPEN}\tif bad(p) {{\n\t\treturn nil, nil\n\t}}\n\tf.Close()\n\treturn nil, nil\n"
    );
    expect(
        &go(&leak, &[])?,
        &[
            "release f app.go:4+",
            "| open :9 if :8 bad(p) | released :12",
        ],
    )?;
    let fixed = leak.replace("bad(p) {\n", "bad(p) {\n\t\tf.Close()\n");
    expect(&go(&fixed, &[])?, &[])?;
    expect(&go(&fixed, &["--all"])?, &["| released :10, :13"])?;
    // Another receiver releases another instance.
    let wrong = fixed.replacen("f.Close()", "g.Close()", 1);
    expect(&go(&wrong, &[])?, &["| open :10 if :8 bad(p)"])?;
    // The failed acquisition itself never counts.
    expect(
        &go(
            &format!("{OPEN}\tdefer f.Close()\n\treturn nil, nil\n"),
            &[],
        )?,
        &[],
    )
}

#[test]
fn go_failure_tests_decide_whether_the_resource_exists() -> TestResult {
    let end = "\tdefer f.Close()\n\treturn nil, nil\n";
    for test in [
        "err != nil || f == nil",
        "f == nil",
        "os.IsNotExist(err)",
        "err == io.EOF",
        "!(err == nil)",
    ] {
        let body =
            format!("\tf, err := os.Open(p)\n\tif {test} {{\n\t\treturn nil, err\n\t}}\n{end}");
        expect(&go(&body, &[])?, &[])?;
    }
    for test in ["err == nil", "p == \"\"", "err != nil || p == \"\""] {
        let body =
            format!("\tf, err := os.Open(p)\n\tif {test} {{\n\t\treturn nil, err\n\t}}\n{end}");
        let rows = go(&body, &["--all"])?;
        assert!(
            rows.iter().any(|row| row.contains("| open")),
            "{test}: {rows:?}"
        );
    }
    Ok(())
}

#[test]
fn go_deferred_cleanup_follows_the_error_that_is_returned() -> TestResult {
    let source = |result: &str| {
        format!(
            "package app\n\nfunc run(p string) {result} {{\n\tf, err := os.Create(p)\n\tif err != nil {{\n\t\treturn err\n\t}}\n\tdefer func() {{\n\t\tif err != nil {{\n\t\t\tf.Close()\n\t\t}}\n\t}}()\n\tif err := fill(f); err != nil {{\n\t\treturn err\n\t}}\n\treturn f.Close()\n}}\n"
        )
    };
    // The closure sees the named result, never the inner `err` of an unnamed one.
    expect(&rows("app.go", &source("(err error)"), "run", &[])?, &[])?;
    expect(
        &rows("app.go", &source("error"), "run", &[])?,
        &["| open :14 if :13 err != nil"],
    )
}

#[test]
fn go_locks_count_their_own_calls_and_leave_the_callers_lock_alone() -> TestResult {
    let source = |body: &str| format!("package app\n\nfunc (s *S) run(n int) int {{\n{body}}}\n");
    let leak = "\ts.mu.Lock()\n\tif n == 0 {\n\t\treturn 1\n\t}\n\ts.mu.Unlock()\n\treturn n\n";
    expect(
        &rows("app.go", &source(leak), "run", &[])?,
        &["release s.mu app.go:4+", "| open :6 if :5 n == 0"],
    )?;
    // Entered with the lock held, released for a while and taken again.
    let lent = "\ts.mu.Unlock()\n\twait()\n\ts.mu.Lock()\n\treturn n\n";
    expect(&rows("app.go", &source(lent), "run", &[])?, &[])?;
    let twice = "\ts.mu.Lock()\n\ts.mu.Unlock()\n\ts.mu.Unlock()\n\treturn n\n";
    expect(
        &rows("app.go", &source(twice), "run", &[])?,
        &["| again :6"],
    )?;
    let held = "\ts.mu.Lock()\n\tdefer s.mu.Unlock()\n\treturn s.n\n";
    expect(
        &rows("app.go", &source(held), "run", &["--all"])?,
        &["| released :6"],
    )
}

#[test]
fn go_hand_offs_stay_uncertain_and_a_returned_resource_must_be_open() -> TestResult {
    let wrap = format!(
        "{OPEN}\tr := wrap(f)\n\tif bad(r) {{\n\t\tf.Close()\n\t\treturn nil, nil\n\t}}\n\tkeep(r)\n\treturn nil, nil\n"
    );
    expect(&go(&wrap, &[])?, &[])?;
    expect(
        &go(&wrap, &["--all"])?,
        &["| open? :14 to :8 wrap(f)", "| released :11"],
    )?;
    let owner = format!(
        "{OPEN}\tif bad(p) {{\n\t\tf.Close()\n\t\treturn nil, nil\n\t}}\n\treturn f, nil\n"
    );
    expect(&go(&owner, &["--all"])?, &["| returned :12 | released :10"])?;
    let closed = format!("{OPEN}\tdefer f.Close()\n\treturn f, nil\n");
    expect(&go(&closed, &[])?, &["| returned closed :9"])
}

#[test]
fn go_keeps_equal_names_and_iterations_apart() -> TestResult {
    let control = "package app\n\nfunc run(active bool) {\n\tr := acquire(\"1\")\n\tdefer r.close()\n\tif active {\n\t\tr := acquire(\"2\")\n\t\tdefer r.close()\n\t}\n\tdefer r.close()\n\treturn\n}\n";
    let shadowed = rows("app.go", control, "run", &["--all"])?;
    assert!(
        shadowed.len() == 2 && shadowed.iter().all(|r| r.contains("| deferred :11")),
        "{shadowed:?}"
    );
    // The closure reads the variable at the exit, so only the second instance is released.
    let source = "package app\n\nfunc run() {\n\tr := acquire(\"1\")\n\tdefer func() { r.close() }()\n\tr = acquire(\"2\")\n\treturn\n}\n";
    let rebound = rows("app.go", source, "run", &["--all"])?;
    assert!(
        rebound.len() == 2
            && rebound[0].contains("| lost :6")
            && rebound[1].contains("| released :7"),
        "{rebound:?}"
    );
    let looped = "package app\n\nfunc run(names []string) {\n\tfor _, n := range names {\n\t\tf := open(n)\n\t\tif skip(n) {\n\t\t\tcontinue\n\t\t}\n\t\tf.Close()\n\t}\n}\n";
    let all = rows("app.go", looped, "run", &["--all"])?;
    assert!(all.len() == 1 && all[0].contains("| lost? :5"), "{all:?}");
    Ok(())
}

#[test]
fn go_partial_initialization_names_what_is_still_owned() -> TestResult {
    let source = |first: &str| {
        format!(
            "package app\n\nfunc run() (*T, error) {{\n\ta, err := openA()\n\tif err != nil {{\n\t\treturn nil, err\n\t}}\n\tb, err := openB()\n\tif err != nil {{\n{first}\t\treturn nil, err\n\t}}\n\tif err := check(); err != nil {{\n\t\ta.Close()\n\t\treturn nil, err\n\t}}\n\tif ready() {{\n\t\ta.Close()\n\t\tb.Close()\n\t\treturn nil, nil\n\t}}\n\treturn &T{{a: a, b: b}}, nil\n}}\n"
        )
    };
    let rows_open = rows("app.go", &source(""), "run", &[])?;
    assert!(
        rows_open.len() == 2
            && rows_open[0].starts_with("release a ")
            && rows_open[0].contains("| open :10 if :9 err != nil | returned :21")
            && rows_open[1].starts_with("release b ")
            && rows_open[1].contains("| open :14 if :12 err != nil"),
        "{rows_open:?}"
    );
    let repaired = rows("app.go", &source("\t\ta.Close()\n"), "run", &[])?;
    assert!(
        repaired.len() == 1 && repaired[0].starts_with("release b "),
        "{repaired:?}"
    );
    Ok(())
}

#[test]
fn python_exceptions_separate_the_guarded_body_from_the_step_before_it() -> TestResult {
    let source = "async def send(client, hook):\n    response = await client.open()\n    await hook(client)\n    try:\n        await response.read()\n        return response\n    except BaseException:\n        await response.aclose()\n        raise\n";
    expect(
        &rows("app.py", source, "send", &[])?,
        &[
            "release response app.py:2+",
            "| returned :6 | released :9 | open on raise :3 hook(client)",
        ],
    )?;
    let inside = source.replace(
        "    await hook(client)\n    try:\n",
        "    try:\n        await hook(client)\n",
    );
    expect(&rows("app.py", &inside, "send", &[])?, &[])?;
    // Cancellation passes `except Exception`.
    let narrow = inside.replace("BaseException", "Exception");
    expect(
        &rows("app.py", &narrow, "send", &[])?,
        &["| open on cancel :4 hook(client)"],
    )?;
    // An ordinary raise stops at `except Exception`; a cancellation does not.
    let raised = "def run(flag):\n    a = open_a()\n    try:\n        if flag:\n            raise ValueError(flag)\n    except Exception:\n        pass\n    a.close()\n";
    expect(&rows("app.py", raised, "run", &[])?, &[])?;
    let cancelled = raised.replace("ValueError(flag)", "asyncio.CancelledError()");
    expect(
        &rows("app.py", &cancelled, "run", &[])?,
        &["| open :5 if :4 flag | released :8"],
    )?;
    // `except OSError` can catch what the body raises, so no exit is certainly open.
    let alias = raised.replace(
        "except Exception:\n        pass",
        "except OSError:\n        a.close()\n        raise",
    );
    expect(&rows("app.py", &alias, "run", &[])?, &[])?;
    expect(
        &rows("app.py", &alias, "run", &["--all"])?,
        &["| open? :5 if :4 flag | released :8, :9"],
    )?;
    let sync = "def load(path, parse):\n    f = open(path)\n    try:\n        return parse(1)\n    finally:\n        f.close()\n";
    expect(&rows("app.py", sync, "load", &[])?, &[])?;
    expect(
        &rows("app.py", sync, "load", &["--all"])?,
        &["| released :4"],
    )
}

#[test]
fn python_first_cleanup_can_skip_the_second_one() -> TestResult {
    let source = "def run():\n    a = open_a()\n    b = open_b()\n    try:\n        work()\n    finally:\n        a.close()\n        b.close()\n";
    let all = rows("app.py", source, "run", &["--all"])?;
    assert!(
        all.len() == 2
            && all[0].contains("| open on raise :3 open_b()")
            && all[1].contains("| open on raise :7 a.close()"),
        "{all:?}"
    );
    let nested = source.replace(
        "        a.close()\n        b.close()\n",
        "        try:\n            a.close()\n        finally:\n            b.close()\n",
    );
    let all = rows("app.py", &nested, "run", &["--all"])?;
    assert!(all.len() == 2 && !all[1].contains("open on"), "{all:?}");
    // The failing finalizer of a return still meets the handler around it.
    let outer = "def run():\n    a = open_a()\n    try:\n        try:\n            return 1\n        finally:\n            step()\n    except BaseException:\n        return 2\n    finally:\n        log()\n        a.close()\n";
    let all = rows("app.py", outer, "run", &["--all"])?;
    assert!(
        all.len() == 1 && all[0].contains("| released :5, :9 | open on raise :11 log()"),
        "{all:?}"
    );
    // `closing` releases on every way out of its body, not before it.
    let managed = "def run(flag):\n    a = open_a()\n    if flag:\n        return None\n    with closing(a):\n        work()\n";
    expect(
        &rows("app.py", managed, "run", &[])?,
        &["| open :4 if :3 flag | released :6"],
    )?;
    // Entering a lock says nothing about the object before.
    let lock = managed.replace("closing(a)", "a");
    expect(&rows("app.py", &lock, "run", &["--all"])?, &[])
}

#[test]
fn typescript_finally_and_block_scopes_decide_the_exit() -> TestResult {
    let source = "export async function run(pool: Pool, n: number) {\n  const client = await pool.connect();\n  if (n === 0) {\n    return null;\n  }\n  try {\n    return await client.query(n);\n  } finally {\n    client.release();\n  }\n}\n";
    expect(
        &rows("app.ts", source, "run", &[])?,
        &[
            "release client app.ts:2+",
            "| open :4 if :3 (n === 0)",
            "| released :7",
        ],
    )?;
    let using = source.replace("const client", "using client");
    let guarded = source.replace(
        "    return null;\n",
        "    client.release();\n    return null;\n",
    );
    expect(&rows("app.ts", &guarded, "run", &[])?, &[])?;
    assert!(rows("app.ts", &using, "run", &["--all"])?.len() <= 1);
    let method = "class Store {\n  load(n: number) {\n    const file = open(n);\n    {\n      const file = other(n);\n      file.close();\n    }\n    return n;\n  }\n}\n";
    // The inner constant is another variable, and only that one has a release.
    expect(
        &rows("app.ts", method, "load", &["--all"])?,
        &["release file app.ts:5+", "| released :8"],
    )
}

#[test]
fn a_cited_line_and_json_carry_the_same_verdict_after_an_edit() -> TestResult {
    let root = support::exclusive_dir("release-exits")?;
    let source = format!(
        "package app\n\nfunc run(p string) (*os.File, error) {{\n{OPEN}\tif bad(p) {{\n\t\tf.Close()\n\t\treturn nil, nil\n\t}}\n\tf.Close()\n\treturn nil, nil\n}}\n"
    );
    let file = root.join("app.go");
    fs::write(&file, &source)?;
    expect(&show(&root, "app.go:10", &[])?, &["| released :10, :13"])?;
    expect(&show(&root, "app.go:9", &[])?, &[])?;
    fs::write(
        &file,
        source.replacen("\t\tf.Close()\n", "\t\tg.Close()\n", 1),
    )?;
    let text = show(&root, "app.go:10", &[])?;
    expect(&text, &["| open :10 if :8 bad(p) | released :13"])?;
    let json = show(&root, "app.go:10", &["--json"])?;
    expect(
        &json,
        &[
            "\"name\":\"f\"",
            "\"line\":4",
            "| open :10 if :8 bad(p)",
            "\"conf\":\"inferred\"",
        ],
    )?;
    let fresh = support::exclusive_dir("release-exits")?;
    fs::copy(&file, fresh.join("app.go"))?;
    assert_eq!(show(&fresh, "app.go:10", &[])?, text);
    fs::write(&file, &source)?;
    expect(&show(&root, "app.go:10", &[])?, &["| released :10, :13"])?;
    fs::remove_dir_all(fresh)?;
    fs::remove_dir_all(root)?;
    Ok(())
}
