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

fn c(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let source = format!("#include <stdio.h>\nint run(const char *p, int n) {{\n{body}}}\n");
    rows("app.c", &source, "run", &[])
}

const FILE: &str = "\tFILE *f = fopen(p, \"r\");\n\tif (!f)\n\t\treturn -1;\n";

/// Each pair differs in one thing: the first has a finding, the second must have none.
#[test]
fn c_exits_name_the_jump_that_leaves_a_resource_open() -> TestResult {
    let pairs = [
        (
            format!("{FILE}\tif (n < 0)\n\t\treturn -2;\n\tfclose(f);\n\treturn 0;\n"),
            &["release f", "open :7 if :6 (n < 0)", "released :9"][..],
            format!("{FILE}\tif (n < 0) {{\n\t\tfclose(f);\n\t\treturn -2;\n\t}}\n\tfclose(f);\n\treturn 0;\n"),
        ),
        // A jump runs the clean-up behind its label and nothing else.
        (
            format!("{FILE}\tif (n < 0)\n\t\tgoto out;\n\tn = 1;\nclose:\n\tfclose(f);\nout:\n\treturn n;\n"),
            &["open :7 if :6 (n < 0)"][..],
            format!("{FILE}\tif (n < 0)\n\t\tgoto close;\n\tn = 1;\nclose:\n\tfclose(f);\nout:\n\treturn n;\n"),
        ),
        // A negative descriptor is none.
        (
            "\tint fd;\n\tif ((fd = open(p, 0)) < 0)\n\t\treturn -1;\n\tif (n == 3)\n\t\treturn -2;\n\tclose(fd);\n\treturn 0;\n".to_owned(),
            &["release fd", "open :7 if :6 (n == 3)"][..],
            "\tint fd;\n\tif ((fd = open(p, 0)) < 0)\n\t\treturn -1;\n\tclose(fd);\n\treturn 0;\n".to_owned(),
        ),
        // A case without a jump at its end runs into the next one.
        (
            format!("{FILE}\tswitch (n) {{\n\tcase 1:\n\t\tfclose(f);\n\tcase 2:\n\t\treturn 0;\n\t}}\n\tfclose(f);\n\treturn 1;\n"),
            &["open? :10"][..],
            format!("{FILE}\tswitch (n) {{\n\tcase 1:\n\tcase 2:\n\t\tfclose(f);\n\t\treturn 0;\n\t}}\n\tfclose(f);\n\treturn 1;\n"),
        ),
        // The library only reads from the file.
        (
            format!("\tchar b[9];\n{FILE}\tif (fread(b, 1, 9, f) < 9)\n\t\treturn -2;\n\tfclose(f);\n\treturn 0;\n"),
            &["open :8 if :7 (fread(b, 1, 9, f) < 9)"][..],
            format!("{FILE}\tif (adopt(f))\n\t\treturn 0;\n\tfclose(f);\n\treturn 0;\n"),
        ),
        // What was refused is freed, what was accepted belongs to the receiver.
        (
            "\tchar *b = malloc(n);\n\tn++;\n\tif (measure(b) < 0)\n\t\treturn -1;\n\tfree(b);\n\treturn 0;\n".to_owned(),
            &["open :6 if :5 (measure(b) < 0)"][..],
            "\tchar *b = malloc(n);\n\tn++;\n\tif (append(list, b) < 0) {\n\t\tfree(b);\n\t\treturn -1;\n\t}\n\treturn 0;\n".to_owned(),
        ),
        // The same question at the acquisition and at the exit.
        (
            "\tchar *b = NULL;\n\tif (n > 1)\n\t\tb = malloc(n);\n\tif (ready)\n\t\treturn -1;\n\tfree(b);\n\treturn 0;\n".to_owned(),
            &["open :7 if :6 (ready)"][..],
            "\tchar *b = NULL;\n\tif (n > 1)\n\t\tb = malloc(n);\n\tif (n < 1)\n\t\treturn -1;\n\tfree(b);\n\treturn 0;\n".to_owned(),
        ),
    ];
    for (open, pieces, repaired) in pairs {
        let found = c(&open)?;
        if pieces[0].starts_with("open?") {
            expect(&found, &[])?;
        } else {
            expect(&found, pieces)?;
        }
        expect(&c(&repaired)?, &[])?;
    }
    Ok(())
}

#[test]
fn c_values_that_belong_to_others_are_no_resource() -> TestResult {
    let leave = "\tif (n < 0)\n\t\treturn -2;\n";
    for body in [
        // Looked up, only a later value of the variable is owned.
        format!("\tchar *b = find_name(p);\n{leave}\tb = strdup(p);\n\tfree(b);\n\treturn 0;\n"),
        // The function gives back what another call made.
        format!(
            "\tchar *b = current_name(p);\n{leave}\tb = strdup(p);\n\tfree(b);\n\treturn 0;\n"
        ),
        // It outlives the function.
        format!("\tstatic char *b;\n\tb = malloc(9);\n{leave}\tfree(b);\n\treturn 0;\n"),
        format!("\tcache = malloc(9);\n{leave}\tfree(cache);\n\treturn 0;\n"),
        // The compiler releases it.
        format!("\t__attribute__((cleanup(drop))) char *b = malloc(9);\n{leave}\tfree(b);\n\treturn 0;\n"),
        // The call says through its own argument whether there is a value.
        "\tint bad;\n\tchar *b = load(p, &bad);\n\tif (bad)\n\t\treturn -1;\n\tfree(b);\n\treturn 0;\n".to_owned(),
        "\tchar *b, *c;\n\tc = b = malloc(9);\n\tif (!c)\n\t\treturn -1;\n\tfree(b);\n\treturn 0;\n".to_owned(),
        "\tchar *b = malloc(9);\n\tassert(b == NULL);\n\tb = malloc(3);\n\tfree(b);\n\treturn 0;\n".to_owned(),
        format!("\tchar *b = malloc(9);\n\tkeep->name = b;\n{leave}\tfree(b);\n\treturn 0;\n"),
        format!("\tint size = byte_count(p);\n\tsize_t all = total_size(p);\n{leave}\tstat_free(all);\n\treturn size;\n"),
    ] {
        expect(&c(&body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

#[test]
fn c_locks_belong_to_their_pair_and_operand() -> TestResult {
    let lock = "\tpthread_mutex_lock(&d->mu);\n\tif (n)\n";
    let rest = "\tpthread_mutex_unlock(&d->mu);\n\treturn 0;\n";
    let found = c(&format!("{lock}\t\treturn -1;\n{rest}"))?;
    expect(
        &found,
        &["release &d->mu", "open :5 if :4 (n)", "released :7"],
    )?;
    for body in [
        format!("{lock}\t\tgoto out;\n\tn = 2;\nout:\n{rest}"),
        // The lock of the caller, given up for a while.
        "\tpthread_mutex_unlock(&d->mu);\n\tif (n)\n\t\treturn -1;\n\tpthread_mutex_lock(&d->mu);\n\treturn 0;\n".to_owned(),
        // A lock that can be refused.
        "\tif (mutex_trylock(&d->mu))\n\t\treturn -1;\n\tmutex_unlock(&d->mu);\n\treturn 0;\n".to_owned(),
        // Two locks with one operand.
        "\tpeers_rlock(d);\n\tpeer_lock(d);\n\tpeer_unlock(d);\n\tpeers_unlock(d);\n\treturn 0;\n".to_owned(),
    ] {
        expect(&c(&body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

fn java(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let source =
        format!("class App {{\n\tint run(String p, int n) throws Exception {{\n{body}\t}}\n}}\n");
    rows("App.java", &source, "run", &[])
}

fn csharp(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let source =
        format!("class App {{\n\tasync Task<int> Run(string p, int n) {{\n{body}\t}}\n}}\n");
    rows("App.cs", &source, "Run", &[])
}

const INPUT: &str = "\t\tvar in = new FileInputStream(p);\n";

#[test]
fn java_exits_without_a_release_are_open_and_their_repairs_are_not() -> TestResult {
    let read = "\t\ttry {\n\t\t\tn = in.read();\n\t\t} finally {\n\t\t\tin.close();\n\t\t}\n\t\treturn n;\n";
    let pairs = [
        (
            format!("{INPUT}\t\tif (n < 0) return -1;\n\t\tin.close();\n\t\treturn 0;\n"),
            &["release in", "open :4 if :4 (n < 0)", "released :6"][..],
            format!("{INPUT}\t\tif (n < 0) {{ in.close(); return -1; }}\n\t\tin.close();\n\t\treturn 0;\n"),
        ),
        // The call stands in front of the `try` that protects the file.
        (
            format!("{INPUT}\t\tcheck(p);\n{read}"),
            &["open on raise :4 check(p)", "released :10"][..],
            format!("\t\tcheck(p);\n{INPUT}{read}"),
        ),
        // `case` of the old form runs into the next one.
        (
            format!("{INPUT}\t\tswitch (n) {{\n\t\t\tcase 1: return 1;\n\t\t\tdefault: in.close();\n\t\t}}\n\t\treturn 0;\n"),
            &["open :5 if :5 case 1", "released :8"][..],
            format!("{INPUT}\t\tswitch (n) {{\n\t\t\tcase 1: n++;\n\t\t\tdefault: in.close(); return 1;\n\t\t}}\n"),
        ),
        (
            "\t\tgate.lock();\n\t\tif (n < 0) return -1;\n\t\tgate.unlock();\n\t\treturn 0;\n".to_owned(),
            &["release gate", "open :4 if :4 (n < 0)"][..],
            "\t\tgate.lock();\n\t\ttry {\n\t\t\tif (n < 0) return -1;\n\t\t} finally {\n\t\t\tgate.unlock();\n\t\t}\n\t\treturn 0;\n".to_owned(),
        ),
        (
            format!("{INPUT}\t\tn = in.read();\n\t\tin = new FileInputStream(\"b\");\n\t\tin.close();\n\t\treturn n;\n"),
            &["lost :5"][..],
            format!("{INPUT}\t\tn = in.read();\n\t\tin.close();\n\t\tin = new FileInputStream(\"b\");\n\t\tin.close();\n\t\treturn n;\n"),
        ),
    ];
    for (open, pieces, repaired) in pairs {
        expect(&java(&open)?, pieces).map_err(|error| format!("{open}: {error}"))?;
        expect(&java(&repaired)?, &[]).map_err(|error| format!("{repaired}: {error}"))?;
    }
    Ok(())
}

#[test]
fn java_values_without_an_obligation_give_no_finding() -> TestResult {
    let early = "\t\tif (n < 0) return -1;\n";
    for body in [
        // The statement releases it.
        "\t\ttry (var in = new FileInputStream(p)) {\n\t\t\tif (n < 0) return -1;\n\t\t\tin.close();\n\t\t}\n\t\treturn 0;\n".to_owned(),
        // Success hands the file on, only a failure closes it.
        format!("{INPUT}\t\ttry {{\n\t\t\tstart(in);\n\t\t}} catch (IOException e) {{\n\t\t\tin.close();\n\t\t\tthrow e;\n\t\t}}\n\t\treturn 0;\n"),
        format!("{INPUT}\t\tif (known(p)) {{\n\t\t\tin.close();\n\t\t\tthrow new IllegalStateException(p);\n\t\t}}\n\t\treturn 0;\n"),
        // No protection anywhere: nobody planned for an exception.
        format!("{INPUT}\t\tn = in.read();\n\t\tin.close();\n\t\tcheck(p);\n\t\treturn n;\n"),
        // The clean-up itself fails.
        format!("{INPUT}\t\ttry {{\n\t\t\tn = in.read();\n\t\t}} finally {{\n\t\t\tcount(n);\n\t\t\tin.close();\n\t\t}}\n\t\treturn n;\n"),
        // A part of something else, memory, a number.
        format!("\t\tvar user = session.getUser();\n{early}\t\tuser.close();\n\t\treturn 0;\n"),
        format!("\t\tvar out = new ByteArrayOutputStream();\n{early}\t\tout.close();\n\t\treturn 0;\n"),
        format!("\t\tint count = method.count();\n{early}\t\tcloseAll(count);\n\t\treturn 0;\n"),
        format!("\t\tvar node = new Node(n);\n{early}\t\tcloseScope(node, true);\n\t\treturn 0;\n"),
        // The name of the method says that the writer ends here.
        "\t\tvar w = new Writer(p);\n\t\tw.rollback();\n\t\tw = new Writer(p);\n\t\tw.close();\n\t\treturn 0;\n".to_owned(),
        // The connection closes its statements.
        "\t\tvar s = con.createStatement();\n\t\ts.run();\n\t\ts = con.createStatement();\n\t\ts.close();\n\t\treturn 0;\n".to_owned(),
        // A lock that the same thread takes twice.
        "\t\tgate.lock();\n\t\ttry {\n\t\t\tgate.lock();\n\t\t\tgate.unlock();\n\t\t} finally {\n\t\t\tgate.unlock();\n\t\t}\n\t\treturn 0;\n".to_owned(),
        // Two variables of one name.
        "\t\tif (n > 1) { var in = new FileInputStream(p); keep(in); return 1; }\n\t\tvar in = new FileInputStream(p);\n\t\tin.close();\n\t\treturn 0;\n".to_owned(),
    ] {
        expect(&java(&body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

#[test]
fn csharp_exits_follow_using_and_awaited_calls() -> TestResult {
    let open = "\t\tvar file = await OpenAsync(p);\n";
    let found = csharp(&format!(
        "{open}\t\tif (n < 0) return -1;\n\t\tfile.Dispose();\n\t\treturn 0;\n"
    ))?;
    expect(
        &found,
        &["release file", "open :4 if :4 n < 0", "released :6"],
    )?;
    let found = csharp(
        "\t\tawait gate.WaitAsync();\n\t\tawait Load(p);\n\t\ttry { Save(p); } finally { gate.Release(); }\n\t\treturn 0;\n",
    )?;
    expect(&found, &["release gate", "open on raise :4 Load(p)"])?;
    for body in [
        "\t\tusing var file = await OpenAsync(p);\n\t\tif (n < 0) return -1;\n\t\tfile.Dispose();\n\t\treturn 0;\n".to_owned(),
        format!("{open}\t\ttry {{\n\t\t\tif (n < 0) return -1;\n\t\t}} finally {{\n\t\t\tfile?.Dispose();\n\t\t}}\n\t\treturn 0;\n"),
        format!("{open}\t\tif (file is null) return -1;\n\t\tfile.Dispose();\n\t\treturn 0;\n"),
        // Waiting for the lock is no exit that holds it.
        "\t\tawait gate.WaitAsync();\n\t\ttry { Save(p); } finally { gate.Release(); }\n\t\treturn 0;\n".to_owned(),
        // `Wait` with a limit can be refused.
        "\t\tif (!gate.Wait(5)) return -1;\n\t\tgate.Release();\n\t\treturn 0;\n".to_owned(),
    ] {
        expect(&csharp(&body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

fn cpp(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let source = format!(
        "static Node *shown(Tree *t) {{\n\treturn static_cast<Node *>(tree_get(t));\n}}\n\nint run(const char *p, int n) {{\n{body}}}\n"
    );
    rows("app.cpp", &source, "run", &[])
}

#[test]
fn cpp_exits_follow_new_delete_throw_and_catch() -> TestResult {
    let node = "\tauto *node = new Node(n);\n";
    let pairs = [
        (
            format!("{node}\tif (n < 0)\n\t\tthrow Error(p);\n\tdelete node;\n\treturn 0;\n"),
            &["release node", "open :8 if :7 (n < 0)", "released :10"][..],
            format!("{node}\tif (n < 0) {{\n\t\tdelete node;\n\t\tthrow Error(p);\n\t}}\n\tdelete node;\n\treturn 0;\n"),
        ),
        // A handler that comes back without the release.
        (
            format!("{node}\ttry {{\n\t\tload(p);\n\t}} catch (const Error &e) {{\n\t\treturn -1;\n\t}}\n\tdelete node;\n\treturn 0;\n"),
            &["open :10"][..],
            format!("{node}\ttry {{\n\t\tload(p);\n\t}} catch (const Error &e) {{\n\t\tdelete node;\n\t\treturn -1;\n\t}}\n\tdelete node;\n\treturn 0;\n"),
        ),
        (
            "\tauto *b = static_cast<char *>(std::malloc(n));\n\tif (auto k = size(p); k > 2)\n\t\treturn 1;\n\tstd::free(b);\n\treturn 0;\n".to_owned(),
            &["release b", "open :8 if :7 (auto k = size(p); k > 2)"][..],
            "\tauto *b = static_cast<char *>(std::malloc(n));\n\tif (auto k = size(p); k > 2) {\n\t\tstd::free(b);\n\t\treturn 1;\n\t}\n\tstd::free(b);\n\treturn 0;\n".to_owned(),
        ),
        (
            "\tmutex_.lock();\n\tif (n < 0)\n\t\treturn 1;\n\tmutex_.unlock();\n\treturn 0;\n".to_owned(),
            &["release mutex_", "open :8 if :7 (n < 0)"][..],
            "\tmutex_.lock();\n\tif (n < 0) {\n\t\tmutex_.unlock();\n\t\treturn 1;\n\t}\n\tmutex_.unlock();\n\treturn 0;\n".to_owned(),
        ),
    ];
    for (open, pieces, repaired) in pairs {
        expect(&cpp(&open)?, pieces).map_err(|error| format!("{open}: {error}"))?;
        expect(&cpp(&repaired)?, &[]).map_err(|error| format!("{repaired}: {error}"))?;
    }
    Ok(())
}

#[test]
fn cpp_values_with_an_owner_give_no_finding() -> TestResult {
    let node = "\tauto *node = new Node(n);\n";
    let rest = "\tif (n < 0)\n\t\treturn 1;\n\tdelete node;\n\treturn 0;\n";
    for body in [
        // Handed to an object that can own it.
        format!("{node}\tstd::unique_ptr<Node> owner(node);\n{rest}"),
        format!("{node}\tlist.push_back(std::move(node));\n{rest}"),
        format!("{node}\tauto done = [&] {{ delete node; }};\n{rest}"),
        // Shown by a view, by a function of this file, or built in a given place.
        format!("\tauto *node = view->current();\n{rest}"),
        format!("\tauto *node = shown(tree);\n{rest}"),
        format!("\tauto *node = new (place) Node(n);\n{rest}"),
        // An object by value ends with its scope, a guard gives its lock back.
        "\tauto name = normalize(p);\n\tif (n < 0)\n\t\treturn 1;\n\tdelete_file(name);\n\treturn 0;\n".to_owned(),
        "\tstd::unique_lock guard(mutex_, std::defer_lock);\n\tguard.lock();\n\tif (n < 0)\n\t\treturn 1;\n\tguard.unlock();\n\treturn 0;\n".to_owned(),
        // The caller can hold the lock.
        "\tif (n > 0)\n\t\tmutex_.lock();\n\tmutex_.unlock();\n\tif (p)\n\t\tmutex_.lock();\n\treturn 0;\n".to_owned(),
        // The answer whether there is a descriptor waits in a variable.
        "\tint fd;\n\tbool again;\n\tdo {\n\t\tfd = accept(n);\n\t\tagain = fd == -1 && errno == EINTR;\n\t} while (again);\n\tclose(fd);\n\treturn 0;\n".to_owned(),
    ] {
        expect(&cpp(&body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

fn kotlin(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let source = format!("class App {{\n\tfun run(p: String, n: Int): Int {{\n{body}\t}}\n}}\n");
    rows("App.kt", &source, "run", &[])
}

#[test]
fn kotlin_exits_follow_branches_and_scope_functions() -> TestResult {
    let open = "\t\tval file = FileInputStream(p)\n";
    let pairs = [
        (
            format!("{open}\t\tif (n < 0) return -1\n\t\tfile.close()\n\t\treturn 0\n"),
            &["release file", "open :4 if :4 n < 0", "released :6"][..],
            format!("{open}\t\tif (n < 0) {{ file.close(); return -1 }}\n\t\tfile.close()\n\t\treturn 0\n"),
        ),
        // `use` protects from its first line on.
        (
            format!("{open}\t\tcheck(p)\n\t\treturn file.use {{ it.read() }}\n"),
            &["open on raise :4 check(p)", "released :5"][..],
            format!("\t\tcheck(p)\n{open}\t\treturn file.use {{ it.read() }}\n"),
        ),
        (
            format!("{open}\t\twhen (n) {{\n\t\t\t1 -> return 1\n\t\t\telse -> file.close()\n\t\t}}\n\t\treturn 0\n"),
            &["open :5 if :5 1", "released :8"][..],
            format!("{open}\t\twhen (n) {{\n\t\t\t1 -> file.close()\n\t\t\telse -> file.close()\n\t\t}}\n\t\treturn 0\n"),
        ),
        // `it` is the file.
        (
            format!("{open}\t\tif (n < 0) return -1\n\t\tfile.let {{ it.close() }}\n\t\treturn 0\n"),
            &["open :4 if :4 n < 0", "released :6"][..],
            format!("{open}\t\tfile.let {{ it.close() }}\n\t\tif (n < 0) return -1\n\t\treturn 0\n"),
        ),
        (
            "\t\tval file = open(p) ?: return -1\n\t\tif (n < 0) return -2\n\t\tfile.close()\n\t\treturn 0\n".to_owned(),
            &["open :4 if :4 n < 0", "released :6"][..],
            "\t\tval file = open(p) ?: return -1\n\t\tfile.close()\n\t\tif (n < 0) return -2\n\t\treturn 0\n".to_owned(),
        ),
        // The lambda runs in place, so its `return` leaves the function.
        (
            format!("{open}\t\tsynchronized(gate) {{\n\t\t\tif (n < 0) return -1\n\t\t}}\n\t\tfile.close()\n\t\treturn 0\n"),
            &["open :5 if :5 n < 0"][..],
            format!("{open}\t\tsynchronized(gate) {{\n\t\t\tif (n < 0) n++\n\t\t}}\n\t\tfile.close()\n\t\treturn 0\n"),
        ),
        (
            "\t\tgate.lock()\n\t\tif (n < 0) return -1\n\t\tgate.unlock()\n\t\treturn 0\n".to_owned(),
            &["release gate", "open :4 if :4 n < 0"][..],
            "\t\tgate.lock()\n\t\ttry {\n\t\t\tif (n < 0) return -1\n\t\t} finally {\n\t\t\tgate.unlock()\n\t\t}\n\t\treturn 0\n".to_owned(),
        ),
    ];
    for (open, pieces, repaired) in pairs {
        expect(&kotlin(&open)?, pieces).map_err(|error| format!("{open}: {error}"))?;
        expect(&kotlin(&repaired)?, &[]).map_err(|error| format!("{repaired}: {error}"))?;
    }
    for body in [
        // No value, no obligation.
        "\t\tval file = open(p) ?: return -1\n\t\tfile.close()\n\t\treturn 0\n".to_owned(),
        "\t\tval file = open(p)\n\t\tif (file == null) return -1\n\t\tfile.close()\n\t\treturn 0\n".to_owned(),
        // `it` is the file.
        "\t\tvar file: Input? = null\n\t\ttry {\n\t\t\tfile = open(p)\n\t\t\tif (n < 0) return -1\n\t\t} finally {\n\t\t\tfile?.let { it.close() }\n\t\t}\n\t\treturn 0\n".to_owned(),
        // The register owns what it accepts.
        format!("{open}\t\tif (!accept(file)) {{\n\t\t\tfile.close()\n\t\t\treturn -1\n\t\t}}\n\t\treturn 0\n"),
        // A clock does not fail.
        format!("{open}\t\tval start = System.nanoTime()\n\t\treturn file.use {{ it.read() }}\n"),
    ] {
        expect(&kotlin(&body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

fn swift(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let source = format!("func run(p: String, n: Int) throws -> Int {{\n{body}}}\n");
    rows("App.swift", &source, "run", &[])
}

#[test]
fn swift_exits_follow_defer_guard_and_try() -> TestResult {
    let bytes = "\tlet bytes = UnsafeMutablePointer<Int>.allocate(capacity: n)\n";
    let pairs = [
        (
            "\tgate.lock()\n\tif n < 0 { return -1 }\n\tgate.unlock()\n\treturn 0\n".to_owned(),
            &["release gate", "open :3 if :3 n < 0", "released :5"][..],
            "\tgate.lock()\n\tdefer { gate.unlock() }\n\tif n < 0 { return -1 }\n\treturn 0\n".to_owned(),
        ),
        // Only a call behind `try` leaves the function.
        (
            format!("{bytes}\ttry load(p)\n\tdefer {{ bytes.deallocate() }}\n\ttry load(p)\n\treturn 0\n"),
            &["release bytes", "open on raise :3 load(p)", "released :6"][..],
            format!("{bytes}\tload(p)\n\tdefer {{ bytes.deallocate() }}\n\ttry load(p)\n\treturn 0\n"),
        ),
        // The value exists behind `guard let`.
        (
            "\tguard let file = open(p) else { return 1 }\n\tguard n > 2, p != \"\" else { return 3 }\n\tfile.close()\n\treturn 0\n".to_owned(),
            &["open :3 unless :3 n > 2, p != \"\"", "released :5"][..],
            "\tguard let file = open(p) else { return 1 }\n\tfile.close()\n\treturn 0\n".to_owned(),
        ),
        (
            "\tvar file: File? = nil\n\tdo {\n\t\tfile = try open(p)\n\t\ttry load(p)\n\t} catch {\n\t\treturn 2\n\t}\n\tif let kept = file { kept.close() }\n\treturn 0\n".to_owned(),
            &["open :7", "released :10"][..],
            "\tvar file: File? = nil\n\tdo {\n\t\tfile = try open(p)\n\t} catch {\n\t\treturn 2\n\t}\n\tif let kept = file { kept.close() }\n\treturn 0\n".to_owned(),
        ),
        (
            "\tlet fd = socket(n)\n\tswitch n {\n\tcase 1: return 1\n\tdefault: close(fd)\n\t}\n\treturn 0\n".to_owned(),
            &["open :4 if :4 case 1"][..],
            "\tlet fd = socket(n)\n\tswitch n {\n\tcase 1: fallthrough\n\tdefault: close(fd); return 1\n\t}\n}\n\nfunc rest() {\n".to_owned(),
        ),
    ];
    for (open, pieces, repaired) in pairs {
        expect(&swift(&open)?, pieces).map_err(|error| format!("{open}: {error}"))?;
        expect(&swift(&repaired)?, &[]).map_err(|error| format!("{repaired}: {error}"))?;
    }
    for body in [
        "\tlet handle = open(p)\n\tif handle == INVALID_HANDLE_VALUE { return 1 }\n\tclose(handle)\n\treturn 0\n",
        // It closes itself when nobody holds it any more.
        "\tlet file = FileHandle(forReadingAtPath: p)\n\tif n < 0 { return 1 }\n\tfile.close()\n\treturn 0\n",
        // `disposed(by:)` takes the bag and releases nothing.
        "\tvar bag = Bag()\n\tsource.drive(p).disposed(by: bag)\n\tbag = Bag()\n\treturn 0\n",
        // This lock can also be taken in ways that fail.
        "\tgate.lock()\n\tgate.unlock()\n\tcheck(gate.lock(before: n))\n\tgate.unlock()\n\treturn 0\n",
        // Another closure at another time.
        "\tlet file = open(p)\n\tqueue.async { file.close() }\n\tif n < 0 { return 1 }\n\tfile.close()\n\treturn 0\n",
    ] {
        expect(&swift(body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

fn ruby(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    rows("app.rb", &format!("def run(p, n)\n{body}end\n"), "run", &[])
}

#[test]
fn ruby_exits_follow_ensure_modifiers_and_blocks() -> TestResult {
    let open = "\tf = File.open(p)\n";
    let read = "\tbegin\n\t\tf.read\n\tensure\n\t\tf.close\n\tend\n";
    let pairs = [
        (
            format!("{open}\treturn 1 if n < 0\n\tf.close\n\tnil\n"),
            &["release f", "open :3 if :3 n < 0", "released :5"][..],
            format!("{open}\tif n < 0\n\t\tf.close\n\t\treturn 1\n\tend\n\tf.close\n\tnil\n"),
        ),
        // The call stands in front of the `begin` that protects the file.
        (
            format!("{open}\tcheck(p)\n{read}"),
            &["open on raise :3 check(p)", "released :8"][..],
            format!("\tcheck(p)\n{open}{read}"),
        ),
        (
            format!("{open}\tunless n\n\t\traise ArgumentError, \"n\"\n\tend\n\tf.close\n\tnil\n"),
            &["open :4 unless :3 n", "released :7"][..],
            format!("{open}\tunless n\n\t\tf.close\n\t\traise ArgumentError, \"n\"\n\tend\n\tf.close\n\tnil\n"),
        ),
        // A `return` in the block of an iterator leaves the method.
        (
            format!("{open}\tlist.each do |x|\n\t\treturn x if x > n\n\tend\n\tf.close\n\tnil\n"),
            &["open :4 if :4 x > n"][..],
            format!("{open}\tlist.each do |x|\n\t\tnext if x > n\n\tend\n\tf.close\n\tnil\n"),
        ),
        (
            format!("{open}\tcase n\n\twhen 1, 2 then return 1\n\telse f.close\n\tend\n\tnil\n"),
            &["open :4 if :4 when 1, 2"][..],
            format!("{open}\tcase n\n\twhen 1, 2 then f.close\n\telse f.close\n\tend\n\tnil\n"),
        ),
        (
            "\t@gate.lock\n\treturn 1 if n < 0\n\t@gate.unlock\n\tnil\n".to_owned(),
            &["release @gate", "open :3 if :3 n < 0"][..],
            "\t@gate.lock\n\tbegin\n\t\treturn 1 if n < 0\n\tensure\n\t\t@gate.unlock\n\tend\n\tnil\n".to_owned(),
        ),
    ];
    for (open, pieces, repaired) in pairs {
        expect(&ruby(&open)?, pieces).map_err(|error| format!("{open}: {error}"))?;
        expect(&ruby(&repaired)?, &[]).map_err(|error| format!("{repaired}: {error}"))?;
    }
    let early = "\treturn 1 if n < 0\n";
    for body in [
        // The block of `open` closes the file, memory needs no release.
        format!("\tf = File.open(p) {{ |g| g.read }}\n{early}\tf.close\n\tnil\n"),
        format!("\tf = StringIO.new\n{early}\tf.close\n\tnil\n"),
        // A record of a table.
        format!("\tf = Firm.create(p)\n{early}\tf.destroy\n\tnil\n"),
        // Another method can close later what it gave.
        format!("\tf = start_server(p)\n{early}\tf.close\n\tnil\n"),
        format!("{open}\treturn 1 if f.nil?\n\tf.close\n\tnil\n"),
        // The method returns what its last line gives.
        format!("{open}\tif n < 0\n\t\tf.close\n\t\treturn 1\n\tend\n\tf\n"),
        format!("{open}\tf.close\n\tf = File.open(\"b\")\n"),
        // `block_given?` asks and does not fail.
        format!("{open}\treturn f unless block_given?\n{read}"),
    ] {
        expect(&ruby(&body)?, &[]).map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}
