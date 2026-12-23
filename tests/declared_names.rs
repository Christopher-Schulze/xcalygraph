//! Every name of a declaration is a symbol with its own line, and a use of the name leads to it.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

struct Case {
    file: &'static str,
    source: &'static str,
    /// Name, line and the definition that uses it.
    declared: &'static [(&'static str, u32, &'static str)],
    /// Names that only a function, a pattern or an import has.
    others: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        file: "a.go",
        source: "package a\n\nconst First, Second = 1, 2\n\nvar (\n\tThird, Fourth int\n)\n\nfunc useFirst() int { return First }\nfunc useSecond() int { return Second }\nfunc useThird() int { return Third }\nfunc useFourth() int { return Fourth }\nfunc run() { inner, other := 1, 2; _, _ = inner, other }\n",
        declared: &[
            ("First", 3, "useFirst"),
            ("Second", 3, "useSecond"),
            ("Third", 6, "useThird"),
            ("Fourth", 6, "useFourth"),
        ],
        others: &["inner", "other", "int"],
    },
    Case {
        file: "a.c",
        source: "static const int first = 1,\n  second[] = { 1, 2 },\n  third = 3;\nint useFirst(void) { return first; }\nint useSecond(void) { return second[0]; }\nint useThird(void) { return third; }\nint run(void) { int inner = 1, other = 2; return inner + other; }\n",
        declared: &[
            ("first", 1, "useFirst"),
            ("second", 2, "useSecond"),
            ("third", 3, "useThird"),
        ],
        others: &["inner", "other"],
    },
    Case {
        file: "a.m",
        source: "#import <Foundation/Foundation.h>\nstatic const int first = 1, second = 2;\n@implementation A\n- (int)useFirst { return first; }\n- (int)useSecond { int inner = 1, other = 2; return second; }\n@end\n",
        declared: &[("first", 2, "useFirst"), ("second", 2, "useSecond")],
        others: &["inner", "other"],
    },
    Case {
        file: "A.java",
        source: "class A {\n  static final java.util.Map<String, Integer> FIRST = make(1, 2),\n    SECOND = null;\n  Object useFirst() { return FIRST; }\n  Object useSecond() { int inner = 1, other = 2; return SECOND; }\n  static java.util.Map<String, Integer> make(int a, int b) { return null; }\n}\n",
        declared: &[("FIRST", 2, "useFirst"), ("SECOND", 3, "useSecond")],
        others: &["inner", "other", "Integer"],
    },
    Case {
        file: "A.cs",
        source: "class A {\n  const int First = 1, Second = 2;\n  int UseFirst() { return First; }\n  int UseSecond() { int inner = 1, other = 2; return Second; }\n}\n",
        declared: &[("First", 2, "UseFirst"), ("Second", 2, "UseSecond")],
        others: &["inner", "other"],
    },
    Case {
        file: "A.groovy",
        source: "class A {\n  static final int FIRST = 1, SECOND = 2\n  int useFirst() { return FIRST }\n  int useSecond() { int inner = 1, other = 2; return SECOND }\n}\n",
        declared: &[("FIRST", 2, "useFirst"), ("SECOND", 2, "useSecond")],
        others: &["inner", "other"],
    },
    Case {
        file: "a.dart",
        source: "const first = 1, second = 2;\nint useFirst() { return first; }\nint useSecond() { var inner = 1, other = 2; return second; }\n",
        declared: &[("first", 1, "useFirst"), ("second", 1, "useSecond")],
        others: &["inner", "other"],
    },
    Case {
        file: "a.php",
        source: "<?php\nconst FIRST = 1, SECOND = 2;\nclass A { const THIRD = 3, FOURTH = 4; }\nfunction useFirst() { return FIRST; }\nfunction useSecond() { return SECOND; }\nfunction useThird() { return A::THIRD; }\nfunction useFourth() { return A::FOURTH; }\n",
        declared: &[
            ("FIRST", 2, "useFirst"),
            ("SECOND", 2, "useSecond"),
            ("THIRD", 3, "useThird"),
            ("FOURTH", 3, "useFourth"),
        ],
        others: &[],
    },
    Case {
        file: "a.swift",
        source: "let first = 1, second = 2\nlet (third, fourth) = pair()\nfunc useFirst() -> Int { return first }\nfunc useSecond() -> Int { return second }\nfunc useThird() -> Int { return third }\nfunc useFourth() -> Int { let (inner, other) = pair(); return fourth }\n",
        declared: &[
            ("first", 1, "useFirst"),
            ("second", 1, "useSecond"),
            ("third", 2, "useThird"),
            ("fourth", 2, "useFourth"),
        ],
        others: &["inner", "other"],
    },
    Case {
        file: "a.kt",
        source: "val (first, second) = pair()\nfun useFirst(): Int { return first }\nfun useSecond(): Int { val (inner, other) = pair(); return second }\nval block = { val (deep, deeper) = pair() }\n",
        declared: &[("first", 1, "useFirst"), ("second", 1, "useSecond")],
        others: &["inner", "other", "deep", "deeper"],
    },
    Case {
        file: "a.scala",
        source: "object A {\n  val (first, second) = pair()\n  val third, fourth = 1\n  val Some(fifth) = find()\n  if (ready) { val (deep, deeper) = pair() }\n  def useFirst(): Int = first\n  def useSecond(): Int = second\n  def useThird(): Int = third\n  def useFourth(): Int = fourth\n  def useFifth(): Int = { val (inner, other) = pair(); fifth }\n}\n",
        declared: &[
            ("first", 2, "useFirst"),
            ("second", 2, "useSecond"),
            ("third", 3, "useThird"),
            ("fourth", 3, "useFourth"),
            ("fifth", 4, "useFifth"),
        ],
        others: &["inner", "other", "Some", "deep", "deeper"],
    },
    Case {
        file: "a.vb",
        source: "Public Class A\n Public Const First As Integer = 1, Second As Integer = 2\n Public Function UseFirst() As Integer\n  Return First\n End Function\n Public Function UseSecond() As Integer\n  Dim inner, other As Integer\n  Return Second\n End Function\nEnd Class\n",
        declared: &[("First", 2, "UseFirst"), ("Second", 2, "UseSecond")],
        others: &["inner", "other"],
    },
    Case {
        file: "a.py",
        source: "FIRST, SECOND = 1, 2\n(\n    THIRD,\n    row.name,\n    *REST,  # one, two\n    FOURTH,\n) = more()\nclass A:\n    FIFTH, sixth, SEVENTH = range(3)\ndef use_first():\n    return FIRST + 1\ndef use_second():\n    return SECOND\ndef use_third():\n    return THIRD\ndef use_fourth():\n    inner, other = 1, 2\n    return FOURTH\ndef use_fifth():\n    return A.FIFTH\ndef hidden(FIRST):\n    return FIRST + 2\n",
        declared: &[
            ("FIRST", 1, "use_first"),
            ("SECOND", 1, "use_second"),
            ("THIRD", 3, "use_third"),
            ("FOURTH", 6, "use_fourth"),
            ("FIFTH", 9, "use_fifth"),
        ],
        others: &["inner", "other", "row", "sixth"],
    },
    Case {
        file: "a.rb",
        source: "FIRST, SECOND = 1, 2\nmodule A\n  THIRD, FOURTH = 3, 4\n  def self.use_third\n    THIRD\n  end\n  def self.use_fourth\n    inner, other = 1, 2\n    FOURTH\n  end\nend\ndef use_first\n  FIRST\nend\ndef use_second\n  SECOND\nend\n",
        declared: &[
            ("FIRST", 1, "use_first"),
            ("SECOND", 1, "use_second"),
            ("THIRD", 3, "use_third"),
            ("FOURTH", 3, "use_fourth"),
        ],
        others: &["inner", "other"],
    },
    Case {
        file: "a.jl",
        source: "const FIRST, SECOND = 1, 2\nconst (THIRD, FOURTH) = pair()\nfunction use_first()\n  FIRST\nend\nfunction use_second()\n  SECOND\nend\nfunction use_third()\n  THIRD\nend\nfunction use_fourth()\n  inner, other = 1, 2\n  FOURTH\nend\n",
        declared: &[
            ("FIRST", 1, "use_first"),
            ("SECOND", 1, "use_second"),
            ("THIRD", 2, "use_third"),
            ("FOURTH", 2, "use_fourth"),
        ],
        others: &["inner", "other"],
    },
    Case {
        file: "a.ts",
        source: "const { first, other: second, nested: { third } = {}, ...rest } = load();\nexport const [\n  fourth,\n  fifth = 5,\n] = more();\nexport function useFirst(): number { return first; }\nexport function useSecond(): number { return second(); }\nexport function useThird(): number { return third; }\nexport function useFourth(): number { return fourth; }\nexport function useFifth(): number { const { inner } = load(); return fifth; }\n",
        declared: &[
            ("first", 1, "useFirst"),
            ("second", 1, "useSecond"),
            ("third", 1, "useThird"),
            ("fourth", 3, "useFourth"),
            ("fifth", 4, "useFifth"),
        ],
        others: &["inner", "other", "nested"],
    },
    Case {
        file: "a.js",
        source: "import lib from 'lib';\nconst tools = require('tools');\nconst { first, second } = load();\nconst { taken } = lib;\nconst { required } = require('tools');\nconst { pulled } = tools;\nconst { shown } = defineProps(['shown']);\nexport const { given } = require('tools');\nexport function useGiven() { return given; }\nexport function useFirst() { return first; }\nexport function useSecond() { return second(taken, required, pulled, shown); }\n",
        declared: &[
            ("first", 3, "useFirst"),
            ("second", 3, "useSecond"),
            ("given", 8, "useGiven"),
        ],
        others: &["taken", "required", "pulled", "shown"],
    },
    // Always read by the grammar.
    Case {
        file: "a.jsx",
        source: "import lib from 'lib';\nconst tools = require('tools');\nconst { first, second } = load();\nconst { taken } = lib;\nconst { required } = require('tools');\nconst { pulled } = tools;\nconst { shown } = defineProps(['shown']);\nexport const { given } = require('tools');\nexport function useGiven() { return given; }\nexport function useFirst() { return first; }\nexport function useSecond() { return second(taken, required, pulled, shown); }\n",
        declared: &[
            ("first", 3, "useFirst"),
            ("second", 3, "useSecond"),
            ("given", 8, "useGiven"),
        ],
        others: &["taken", "required", "pulled", "shown"],
    },
    Case {
        file: "a.lua",
        source: "local FIRST, SECOND = 1, 2\nlocal function useFirst() return FIRST end\nlocal function useSecond() local inner, other = 1, 2; return SECOND end\nlocal called, again = load(), load()\n",
        declared: &[("FIRST", 1, "useFirst"), ("SECOND", 1, "useSecond")],
        others: &["inner", "other", "called", "again"],
    },
    Case {
        file: "a.ml",
        source: "let first, second = 1, 2\nlet (third, fourth) = 3, 4\nlet use_first () = first\nlet use_second () = second\nlet use_third () = third\nlet use_fourth () = let inner, other = 1, 2 in fourth\n",
        declared: &[
            ("first", 1, "use_first"),
            ("second", 1, "use_second"),
            ("third", 2, "use_third"),
            ("fourth", 2, "use_fourth"),
        ],
        others: &["inner", "other"],
    },
    Case {
        file: "a.ps1",
        source: "$first, $second = 1, 2\nfunction Use-First { $first }\nfunction Use-Second { $inner, $other = 1, 2; $second }\n",
        declared: &[("first", 1, "Use-First"), ("second", 1, "Use-Second")],
        others: &["inner", "other"],
    },
];

/// The answer to `show name`, or `None` when no symbol has the name.
fn show(name: &str, root: &Path, tree: &Path) -> Result<Option<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", name, "-C"])
        .arg(tree)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    Ok(output.status.success().then_some(text))
}

#[test]
fn every_name_of_a_declaration_is_a_symbol() -> TestResult {
    let root = support::exclusive_dir("declared-names")?;
    let mut wrong = Vec::new();
    for case in CASES {
        let tree = root.join(case.file.replace('.', "-"));
        fs::create_dir_all(&tree)?;
        fs::write(tree.join(case.file), case.source)?;
        for &(name, line, user) in case.declared {
            let answer = show(name, &root, &tree)?.unwrap_or_default();
            let head = format!("{}:{line}-", case.file);
            let users: Vec<&str> = answer
                .lines()
                .filter_map(|line| line.strip_prefix("< "))
                .filter_map(|line| line.split_whitespace().next())
                .map(|user| user.rsplit(['.', ':']).next().unwrap_or(user))
                .collect();
            if !answer.starts_with(&head) || users != [user] {
                wrong.push(format!("{} {name}: {answer}", case.file));
            }
        }
        for name in case.others {
            if let Some(answer) = show(name, &root, &tree)? {
                wrong.push(format!("{} declares no {name}: {answer}", case.file));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `a = f(), b = g()`: each name has its own value and its own signature.
#[test]
fn a_value_belongs_to_its_name() -> TestResult {
    let root = support::exclusive_dir("declared-values")?;
    let tree = root.join("tree");
    fs::create_dir_all(&tree)?;
    fs::write(
        tree.join("A.java"),
        "class A {\n  static final int FIRST = one(), SECOND = two();\n  static int one() { return 1; }\n  static int two() { return 2; }\n}\n",
    )?;
    for (name, signature, called) in [
        ("FIRST", "static final int FIRST = one()", "> A.one "),
        ("SECOND", "static final int SECOND = two()", "> A.two "),
    ] {
        let answer = show(name, &root, &tree)?.unwrap_or_default();
        let lines: Vec<&str> = answer.lines().collect();
        assert_eq!(lines.get(1), Some(&signature), "{answer}");
        let calls: Vec<&&str> = lines.iter().filter(|line| line.starts_with("> ")).collect();
        assert_eq!(calls.len(), 1, "{answer}");
        assert!(calls[0].starts_with(called), "{answer}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A name taken out of an object leads to the member when the object is known.
#[test]
fn a_part_of_a_known_object_leads_to_its_member() -> TestResult {
    let root = support::exclusive_dir("declared-parts")?;
    let tree = root.join("tree");
    fs::create_dir_all(&tree)?;
    fs::write(
        tree.join("a.ts"),
        "const store = {\n  open() { return 1; },\n};\nconst { open } = store;\nconst { close: shut } = unknown;\nexport function useOpen() { return open(); }\nexport function useShut() { return shut(); }\nexport function own() {\n  const { close: shut } = unknown;\n  return shut();\n}\n",
    )?;
    let calls = |name: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let answer = show(name, &root, &tree)?.unwrap_or_default();
        let lines = answer.lines().filter(|line| line.starts_with("> "));
        Ok(lines.map(str::to_owned).collect())
    };
    let open = calls("useOpen")?;
    assert!(open.len() == 1 && open[0].contains("a.ts:2"), "{open:?}");
    let shut = calls("useShut")?;
    assert!(shut.len() == 1 && shut[0].contains("a.ts:5"), "{shut:?}");
    assert_eq!(calls("own")?, Vec::<String>::new());
    fs::remove_dir_all(root)?;
    Ok(())
}
