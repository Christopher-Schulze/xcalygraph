//! Whoever creates an object runs its constructor: `show` and `impact` of the constructor say so,
//! in every language whose constructor is a symbol of its own.

use std::error::Error;
use std::fs;
use std::path::Path;

use super::support;

type TestResult = Result<(), Box<dyn Error>>;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

/// The names of the incoming lines of an answer.
fn users(root: &Path, command: &str, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args([command, name, "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let mut found: Vec<String> = String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| line.strip_prefix("< "))
        .filter_map(|line| {
            let line = line.strip_prefix("1 ").unwrap_or(line);
            let name = line.split(' ').next()?;
            let mark = if line.ends_with('?') { "?" } else { "" };
            Some(format!("{name}{mark}"))
        })
        // Behind the first hop of `impact`.
        .filter(|name| name != "2")
        .collect();
    found.sort();
    found.dedup();
    Ok(found)
}

#[test]
fn a_constructor_is_run_by_whoever_creates_the_object() -> TestResult {
    let root = support::exclusive_dir("constructors")?;
    // `one` creates the class, `two` a subclass without a constructor, `three` one with its own.
    for (file, constructor, source, expected) in [
        (
            "a.py",
            "Row.__init__",
            "class Row:\n    def __init__(self, a):\n        self.a = a\nclass Sub(Row):\n    pass\nclass Own(Row):\n    def __init__(self):\n        self.b = 1\ndef one():\n    return Row(1)\ndef two():\n    return Sub(1)\ndef three():\n    return Own()\n",
            &["one", "two"][..],
        ),
        (
            "a.php",
            "Row.__construct",
            "<?php\nclass Row { public function __construct(int $a) {} }\nclass Sub extends Row { }\nclass Own extends Row { public function __construct() { parent::__construct(1); } }\nfunction one() { return new Row(1); }\nfunction two() { return new Sub(1); }\nfunction three() { return new Own(); }\n",
            &["Own.__construct", "one", "two"],
        ),
        (
            "a.rb",
            "Row.initialize",
            "class Row\n  def initialize(a); end\nend\nclass Sub < Row\nend\nclass Own < Row\n  def initialize; end\nend\ndef one\n  Row.new(1)\nend\ndef two\n  Sub.new(1)\nend\ndef three\n  Own.new\nend\n",
            &["one", "two"],
        ),
        (
            "a.ts",
            "Row.constructor",
            "class Row { constructor(a: number) { } }\nclass Sub extends Row { }\nclass Own extends Row { constructor() { super(1) } }\nfunction one() { return new Row(1) }\nfunction two() { return new Sub(1) }\nfunction three() { return new Own() }\n",
            &["Own.constructor", "one", "two"],
        ),
        (
            "A.java",
            "Row.Row",
            "class Row { Row(int a) { } }\nclass Own extends Row { Own() { super(1); } }\nclass Use {\n  Row one() { return new Row(1); }\n  Row three() { return new Own(); }\n}\n",
            &["Own.Own", "Use.one"],
        ),
        (
            "A.cs",
            "Row.Row",
            "class Row { public Row(int a) { } }\nclass Own : Row { public Own() : base(1) { } }\nclass Use {\n  Row one() { return new Row(1); }\n  Row three() { return new Own(); }\n}\n",
            &["Own.Own", "Use.one"],
        ),
        (
            "A.swift",
            "Row.init",
            "class Row { init(a: Int) { } }\nclass Sub: Row { }\nfunc one() -> Row { return Row(a: 1) }\nfunc two() -> Row { return Sub(a: 1) }\n",
            &["one", "two"],
        ),
        (
            "a.dart",
            "Row.Row",
            "class Row { Row(int a) { } }\nclass Own extends Row { Own() : super(1) { } }\nRow one() { return Row(1); }\nRow three() { return Own(); }\n",
            &["Own.Own", "one"],
        ),
        (
            "A.vb",
            "Row.Row",
            "Class Row\n  Public Sub New(a As Integer)\n  End Sub\nEnd Class\nModule Use\n  Function One() As Row\n    Return New Row(1)\n  End Function\nEnd Module\n",
            &["Use.One"],
        ),
    ] {
        let place = root.join(file.replace('.', "-"));
        fs::create_dir(&place)?;
        fs::write(place.join(file), source)?;
        for command in ["show", "impact"] {
            assert_eq!(
                users(&place, command, constructor)?,
                expected,
                "{command} {file}"
            );
        }
    }
    // Two constructors: the relation does not say which one ran.
    let place = root.join("overloads");
    fs::create_dir(&place)?;
    fs::write(
        place.join("A.java"),
        "class Row {\n  Row(int a) { }\n  Row(String a) { }\n}\nclass Use { Row one() { return new Row(1); } }\n",
    )?;
    assert_eq!(users(&place, "show", "A.java:2")?, ["Use.one?"]);
    fs::remove_dir_all(root)?;
    Ok(())
}
