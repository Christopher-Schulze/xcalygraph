//! Code that nests or repeats far beyond what people write ends no run and hides no other file:
//! generated, minified and damaged sources are part of every large tree.

use std::error::Error;
use std::fs;
use std::time::{Duration, Instant};

use crate::support;

type TestResult = Result<(), Box<dyn Error>>;

/// Indexes a project of the file and a small one beside it, which must be found.
fn indexed(name: &str, file: &str, text: &str) -> Result<(String, Duration), Box<dyn Error>> {
    let root = support::exclusive_dir(name)?;
    fs::write(root.join(file), text)?;
    fs::write(root.join("beside.py"), "def beside_it(): pass\n")?;
    let started = Instant::now();
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
        .args(["show", "beside_it", "-C"])
        .arg(&root)
        .output()?;
    let took = started.elapsed();
    let text = String::from_utf8(output.stdout)?;
    if !output.status.success() || !text.contains("beside_it") {
        return Err(format!("{file}: {:?} {text}", output.status).into());
    }
    let shown = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
        .args(["show", "after_it", "-C"])
        .arg(&root)
        .output()?;
    fs::remove_dir_all(root)?;
    Ok((String::from_utf8(shown.stdout)?, took))
}

/// The reader followed blocks without a limit: the stack ran over and ended the whole run.
#[test]
fn nested_blocks_of_python_end_no_run() -> TestResult {
    for head in ["if x:", "def g(x):", "class A:", "for y in x:"] {
        let mut text = "def f(x):\n".to_owned();
        for level in 1..=1_000 {
            text.push_str(&" ".repeat(level));
            text.push_str(head);
            text.push('\n');
        }
        text.push_str(&format!("{}pass\n", " ".repeat(1_001)));
        indexed("nested-python", "a.py", &text)?;
    }
    indexed(
        "nested-python",
        "a.py",
        &format!("x = a{}\n", "(1)".repeat(20_000)),
    )?;
    Ok(())
}

/// Patterns were read without a limit in Python and Java, and in Swift each one looked through all
/// that stands inside of it.
#[test]
fn nested_patterns_end_no_run() -> TestResult {
    let nested = |open: &str, inner: &str, close: &str| {
        format!("{}{inner}{}", open.repeat(20_000), close.repeat(20_000))
    };
    for (file, text) in [
        (
            "a.py",
            format!(
                "def f(x):\n    match x:\n        case {}: x.go()\n",
                nested("[", "y", "]")
            ),
        ),
        (
            "A.java",
            format!(
                "class A {{ void f(Object x) {{ if (x instanceof {}) y.go(); }} }}\n",
                nested("B(", "var y", ")")
            ),
        ),
        (
            "a.swift",
            format!(
                "func f(x: A) {{ switch x {{ case {}: y.go()\n default: break }} }}\n",
                nested(".a(", "let y", ")")
            ),
        ),
    ] {
        let (_, took) = indexed("nested-patterns", file, &text)?;
        assert!(took.as_secs() < 15, "{file}: {took:?}");
    }
    Ok(())
}

/// Nested calls that fit no reading at first were read again on every level: 40 lambdas in valid
/// code took longer than any run lasts.
#[test]
fn nested_lambdas_of_cpp_are_read_once() -> TestResult {
    let lambdas = (0..40)
        .map(|level| format!("[&](int p{level}) {{ return "))
        .collect::<String>();
    let mapped = format!(
        "{}l{}",
        "mapped(".repeat(80),
        ", [](int x) { return x; })".repeat(80)
    );
    let broken = format!("{}1 $$ ? @ 2{}", "f(".repeat(40), ")".repeat(40));
    for (file, value) in [
        ("a.cpp", format!("{lambdas}1{}", "; }".repeat(40))),
        ("a.cpp", mapped),
        ("a.cpp", broken.clone()),
        ("a.c", broken),
    ] {
        let code = format!("void run(int l) {{ l = {value}; }}\nvoid after_it() {{ run(1); }}\n");
        let (shown, took) = indexed("nested-cpp", file, &code)?;
        assert!(shown.contains("after_it"), "{file}: {shown}");
        assert!(took < Duration::from_secs(30), "{file}: {took:?}");
    }
    Ok(())
}

/// Values that build on each other in one line, the last one asked for first: every answer that met
/// the depth limit was followed again, eight ways on each of eight levels.
#[test]
fn values_on_one_line_are_followed_once() -> TestResult {
    let mut chain = String::new();
    for at in (1..=24).rev() {
        chain.push_str(&format!(
            "var l{at} = l{}.Select(p => p.Next()).ToList(); ",
            at - 1
        ));
    }
    let code = format!(
        "using System.Linq;\npublic class Row {{ public Row Next() => this; public void Go() {{ }} }}\n\
         public class Rows {{ void after_it(System.Collections.Generic.List<Row> l0) {{ {chain}l24[0].Go(); }} }}\n"
    );
    let (shown, took) = indexed("one-line", "a.cs", &code)?;
    assert!(shown.contains("after_it"), "{shown}");
    assert!(took < Duration::from_secs(30), "{took:?}");
    Ok(())
}
