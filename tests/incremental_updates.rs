//! An update after an edit gives the answers of a fresh index, also for files the edit reaches
//! only through others.

use std::fs;
use std::io;
use std::path::Path;

use crate::support;

type TestResult = io::Result<()>;

fn show(root: &Path, index: &str, name: &str) -> io::Result<String> {
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), root)
        .args(["show", name, "-C"])
        .arg(root)
        .arg("--index-dir")
        .arg(root.with_extension(index))
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Builds `files`, replaces `edit.0` by `edit.1` and asserts that `name` then shows `after`,
/// not `before`, as a fresh index does.
fn assert_follows(
    case: &str,
    files: &[(&str, &str)],
    edit: (&str, &str),
    name: &str,
    before: &str,
    after: &str,
) -> TestResult {
    let root = support::exclusive_dir(case)?;
    let tree = root.join("tree");
    for (path, text) in files {
        let path = tree.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)?;
    }
    let first = show(&tree, "updated", name)?;
    assert!(first.contains(before), "{case} before the edit: {first}");
    fs::write(tree.join(edit.0), edit.1)?;
    let updated = show(&tree, "updated", name)?;
    let fresh = show(&tree, "fresh", name)?;
    assert!(fresh.contains(after), "{case} fresh: {fresh}");
    assert!(!fresh.contains(before), "{case} fresh: {fresh}");
    assert_eq!(updated, fresh, "{case}");
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn a_field_type_two_files_away_moves_the_call() -> TestResult {
    assert_follows(
        "update-field-type",
        &[
            ("a.ts", "import { B } from './b'\nexport class A { b: B }\n"),
            (
                "b.ts",
                "import { One, Two } from './c'\nexport class B { c: One }\n",
            ),
            (
                "c.ts",
                "export class One { run() {} }\nexport class Two { run() {} }\n",
            ),
            (
                "f.ts",
                "import { A } from './a'\nexport function f(a: A) { a.b.c.run() }\n",
            ),
        ],
        (
            "b.ts",
            "import { One, Two } from './c'\nexport class B { c: Two }\n",
        ),
        "f",
        "One.run",
        "Two.run",
    )
}

#[test]
fn a_supertype_of_a_type_the_caller_never_names_moves_the_call() -> TestResult {
    assert_follows(
        "update-supertype",
        &[
            ("a.py", "from b import B\nclass A:\n    b: B\n"),
            ("b.py", "from mid import Mid\nclass B(Mid):\n    pass\n"),
            (
                "mid.py",
                "from c import One, Two\nclass Mid(One):\n    pass\n",
            ),
            (
                "c.py",
                "class One:\n    def run(self): pass\nclass Two:\n    def run(self): pass\n",
            ),
            ("f.py", "from a import A\ndef f(a: A):\n    a.b.run()\n"),
        ],
        (
            "mid.py",
            "from c import One, Two\nclass Mid(Two):\n    pass\n",
        ),
        "f",
        "One.run",
        "Two.run",
    )
}

#[test]
fn a_macro_body_moves_the_calls_of_its_users() -> TestResult {
    assert_follows(
        "update-macro-body",
        &[
            (
                "work.h",
                "void first_step(void);\nvoid other_step(void);\n#define RUN() do { \\\n  first_step(); \\\n} while (0)\n",
            ),
            (
                "work.c",
                "#include \"work.h\"\nvoid first_step(void) {}\nvoid other_step(void) {}\n",
            ),
            ("main.c", "#include \"work.h\"\nvoid f(void) { RUN(); }\n"),
        ],
        (
            "work.h",
            "void first_step(void);\nvoid other_step(void);\n#define RUN() do { \\\n  other_step(); \\\n} while (0)\n",
        ),
        "f",
        "first_step",
        "other_step",
    )
}

/// The callback parameter gets its type from an alias two files away, beside a mock and a
/// declaration file with the same names.
#[test]
fn a_swapped_callback_type_moves_the_calls_of_the_handlers() -> TestResult {
    assert_follows(
        "update-callback-type",
        &[
            (
                "left.ts",
                "export class Left { read() { return 'left' } }\nexport class Right { read() { return 'right' } }\n",
            ),
            (
                "mock.test.ts",
                "class Left { read() {} }\nclass Right { read() {} }\n",
            ),
            (
                "other.d.ts",
                "export declare class Left { read(): string }\nexport declare class Right { read(): string }\n",
            ),
            (
                "handler.ts",
                "import type { Left, Right } from './left'\nexport type Handler = (value: Left) => string\n",
            ),
            (
                "app.ts",
                "import type { Handler } from './handler'\nexport const handle: Handler = (value) => value.read()\n",
            ),
        ],
        (
            "handler.ts",
            "import type { Left, Right } from './left'\nexport type Handler = (value: Right) => string\n",
        ),
        "handle",
        "Left.read left.ts",
        "Right.read left.ts",
    )
}
