//! Package constants, variables and generic functions of Go are found wherever an expression
//! reads or calls them, and a local of the same name hides them.

use crate::support;

use std::error::Error;
use std::fs;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

const LIMITS: &str = "package app

type Row struct{ n int }
type Base struct{}

func (Base) Open() {}

type Other struct{}

func (Other) Shut() {}

const Limit = 5

var table = map[int]string{}
var setup = Row{}
var handlers []func(int)

func Map[T, U any](xs []T, f func(T) U) []U { return nil }
func Make[T any]() T                        { var t T; return t }
";

/// Lines of `show taken` that lead from it, for a function `taken` with this body.
fn uses(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let root = support::exclusive_dir("go-reads")?;
    fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.24\n")?;
    fs::create_dir_all(root.join("at"))?;
    fs::write(root.join("at/at.go"), "package at\n\nconst Limit = 7\n")?;
    fs::write(root.join("limits.go"), LIMITS)?;
    let source = format!(
        "package app\n\nimport (\n\t\"example.com/tables\"\n\n\t\"example.com/app/at\"\n)\n\nvar _ = at.Limit\nvar _ = tables.X\n\n{body}\n"
    );
    fs::write(root.join("use.go"), source)?;
    let output = support::command(BINARY, &root)
        .args(["show", "taken", "-C"])
        .arg(&root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    fs::remove_dir_all(root)?;
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("> "))
        .map(str::to_owned)
        .collect())
}

fn function(body: &str) -> String {
    format!("func taken(n int) any {{\n\t{body}\n\treturn nil\n}}")
}

#[test]
fn every_expression_reads_its_package_values() -> TestResult {
    for (body, wanted) in [
        ("if n > Limit { n++ }", "Limit limits.go"),
        ("n = n*(Limit-1)", "Limit limits.go"),
        ("switch n { case Limit: }", "Limit limits.go"),
        ("for i := 0; i < Limit; i++ {}", "Limit limits.go"),
        ("var a [Limit]int; _ = a", "Limit limits.go"),
        ("_ = []int{1}[:Limit]", "Limit limits.go"),
        ("_ = [...]int{Limit: 1}", "Limit limits.go"),
        ("if n > at.Limit { n++ }", "at.go"),
        ("_ = table[n]", "table limits.go"),
        ("table[n] = \"a\"", "table limits.go"),
        ("if setup.n > 1 { n++ }", "setup limits.go"),
        ("handlers[Limit](n)", "handlers "),
    ] {
        let found = uses(&function(body))?;
        assert!(
            found
                .iter()
                .any(|line| line.contains(wanted) && line.ends_with("uses")),
            "{body}: {found:?}"
        );
    }
    for body in [
        "Limit := 1; if n > Limit { n++ }",
        "for Limit := range 3 { n += Limit * 2 }",
        "_ = Row{Limit: n}",
        "Limit: for { break Limit }",
        "if at := setup; at.Limit > n { n++ }",
    ] {
        let found = uses(&function(body))?;
        assert!(
            !found.iter().any(|line| line.contains("Limit")),
            "{body}: {found:?}"
        );
    }
    Ok(())
}

#[test]
fn type_arguments_do_not_hide_a_call() -> TestResult {
    for (body, name) in [
        ("Map[int, string](nil, nil)", "Map"),
        ("Map[Row](nil, nil)", "Map"),
        ("return Make[Row]()", "Make"),
        ("return Make[*Row]()", "Make"),
        ("return Make[[]Row]()", "Make"),
        ("return Make[int]()", "Make"),
    ] {
        let found = uses(&function(body))?;
        assert!(
            found
                .iter()
                .any(|line| line.starts_with(name) && !line.contains("uses")),
            "{body}: {found:?}"
        );
    }
    // An element of a value is called here, not the value.
    for body in [
        "handlers[n](1)",
        "handlers[Limit](1)",
        "handlers[at.Limit](1)",
    ] {
        let found = uses(&function(body))?;
        assert!(
            found
                .iter()
                .any(|line| line.starts_with("handlers") && line.ends_with("uses")),
            "{body}: {found:?}"
        );
    }
    Ok(())
}

#[test]
fn embedded_types_on_following_lines_are_all_inherited() -> TestResult {
    let found = uses(
        "type both struct {\n\tBase\n\tOther `json:\"other\"`\n}\n\nfunc taken(b both) {\n\tb.Open()\n\tb.Shut()\n}",
    )?;
    for method in ["Base.Open ", "Other.Shut "] {
        assert!(
            found.iter().any(|line| line.starts_with(method)),
            "{method}: {found:?}"
        );
    }
    Ok(())
}
