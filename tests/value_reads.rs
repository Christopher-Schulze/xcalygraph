//! A constant is used wherever an expression reads it, and never where a local, a parameter, a
//! pattern or an argument name is spelled like it. One pass serves both extraction paths.

mod support;

use std::error::Error;
use std::fs;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

struct Language {
    file: &'static str,
    /// The file around one statement, which replaces `BODY`.
    source: &'static str,
    reads: &'static [&'static str],
    others: &'static [&'static str],
}

const LANGUAGES: &[Language] = &[
    Language {
        file: "A.java",
        source: "class A {\n static final int limit = 5;\n static int[] table = {1};\n Object taken(java.util.List<Integer> xs, int n) {\n  BODY\n  return null;\n }\n}\n",
        reads: &[
            "use(table[limit]);",
            "int[] a = new int[limit];",
            "for (int i = 0; i < limit; i++) { }",
            "int a = n > 0 ? limit : 2;",
            "use(n, limit);",
            "return limit;",
        ],
        others: &[
            "int limit = n; use(table[limit]);",
            "int a = 1, limit; use(table[limit]);",
            "for (int limit : xs) { use(table[limit]); }",
            "xs.forEach(limit -> use(table[limit]));",
            "xs.reduce(0, (a, limit) -> table[limit]);",
            "int[] limit = null; use(limit[0]);",
            "java.util.List<Integer> limit = xs; use(table[limit.get(0)]);",
            "if (n instanceof Integer limit) use(table[limit]);",
            "try { } catch (Exception limit) { use(table[limit]); }",
            "try (var limit = open()) { use(table[limit]); }",
            "int a = n, b = 2, limit = 3; use(table[limit]);",
            "use(this.limit[0], xs.limit);",
            "limit: for (;;) { break limit; }",
        ],
    },
    Language {
        file: "A.cs",
        source: "class A {\n const int limit = 5;\n static int[] table = {1};\n object taken(System.Collections.Generic.List<int> xs, int n) {\n  BODY\n  return null;\n }\n}\n",
        reads: &[
            "use(table[limit]);",
            "use(limit: limit);",
            "use(ref limit);",
            "var a = new int[limit];",
            "for (int i = 0; i < limit; i++) { }",
            "int a = n > 0 ? limit : 2;",
            "use(n, limit, 3);",
            "return limit;",
            r#"var s = $"{limit}";"#,
        ],
        others: &[
            "int limit = n; use(table[limit]);",
            "int a = 1, limit; use(table[limit]);",
            "foreach (var limit in xs) { use(table[limit]); }",
            "xs.ForEach(limit => use(table[limit]));",
            "xs.Aggregate((a, limit) => table[limit]);",
            "var (a, limit) = f(); use(table[limit]);",
            "(int a, int limit) = f(); use(table[limit]);",
            "int? limit = null; use(table[limit]);",
            "f(out var limit); use(table[limit]);",
            "if (n is int limit) use(table[limit]);",
            "var q = from limit in xs select table[limit];",
            "use(new Row { limit = 5 });",
            "use(limit: 5);",
        ],
    },
    Language {
        file: "A.groovy",
        source: "class A {\n static final int limit = 5\n static def table = [1]\n def taken(xs, n) {\n  BODY\n  return null\n }\n}\n",
        reads: &[
            "use(table[limit])",
            "for (i in 0..limit) { }",
            "use(n, limit)",
            r#"def s = "${limit}""#,
        ],
        others: &[
            "def limit = n; use(table[limit])",
            "def (a, limit) = f(); use(table[limit])",
            "for (limit in xs) { use(table[limit]) }",
            "xs.each { limit -> use(table[limit]) }",
            "xs.inject { a, limit -> table[limit] }",
            "use(limit: 5)",
            "use([limit: 5])",
        ],
    },
    Language {
        file: "a.kt",
        source: "const val limit = 5\nval table = listOf(1)\nfun taken(xs: List<Int>, n: Int): Any? {\n  BODY\n  return null\n}\n",
        reads: &[
            "use(table[limit])",
            "when { limit -> 1 }",
            r"when (n) { 1 -> 2
 limit -> 3 }",
            "n max limit",
            r"f()
  limit",
            "for (i in 0..limit) { }",
            "for (i in 0 until limit) { }",
            "use(n, limit)",
            r#"val s = "$limit""#,
            "if (n in 1..limit) return 1",
        ],
        others: &[
            "val limit = n; use(table[limit])",
            "val (a, limit) = f(); use(table[limit])",
            "for (limit in xs) use(table[limit])",
            "for ((a, limit) in xs) use(table[limit])",
            "xs.forEach { limit -> use(table[limit]) }",
            "xs.fold { a, limit -> table[limit] }",
            "xs.fold { (a, limit) -> table[limit] }",
            "use(limit = 5)",
            "when (val limit = n) { 1 -> use(table[limit]) }",
            "try { } catch (limit: Exception) { use(table[limit]) }",
        ],
    },
    Language {
        file: "a.swift",
        source: "let limit = 5\nlet table = [1]\nfunc taken(xs: [Int], n: Int) -> Any? {\n  BODY\n  return nil\n}\n",
        reads: &[
            "use(table[limit])",
            "use(limit: limit)",
            r"f()
  g(limit)",
            "for i in 0..<limit { }",
            "use(n, limit)",
            r#"let s = "\(limit)""#,
            "let a = n > 0 ? limit : 2",
        ],
        others: &[
            "let limit = n; use(table[limit])",
            "let (a, limit) = f(); use(table[limit])",
            "for limit in xs { use(table[limit]) }",
            "for (a, limit) in xs { use(table[limit]) }",
            "xs.forEach { limit in use(table[limit]) }",
            "xs.reduce(0) { a, limit in table[limit] }",
            "xs.reduce(0) { (a, limit) in table[limit] }",
            "if let limit { use(table[limit]) }",
            "guard let a = n, let limit = a else { return nil }; use(table[limit])",
            "use(limit: 5)",
            "switch n { case .some(let limit): use(table[limit]); default: break }",
            "switch n { case let .pair(a, limit): use(table[limit]); default: break }",
            "use(.limit)",
        ],
    },
    Language {
        file: "a.dart",
        source: "const limit = 5;\nfinal table = [1];\nObject? taken(List<int> xs, int n) {\n  BODY\n  return null;\n}\n",
        reads: &[
            "use(table[limit]);",
            "for (var i = 0; i < limit; i++) { }",
            "use(n, limit);",
            r#"var s = "$limit";"#,
            "var a = n > 0 ? limit : 2;",
        ],
        others: &[
            "var limit = n; use(table[limit]);",
            "int a = 1, limit; use(table[limit]);",
            "for (final limit in xs) { use(table[limit]); }",
            "xs.forEach((limit) => use(table[limit]));",
            "xs.forEach((limit) { use(table[limit]); });",
            "xs.fold(0, (a, limit) => table[limit]);",
            "xs.fold(0, (a, limit) { return table[limit]; });",
            "var (a, limit) = f(); use(table[limit]);",
            "final (a, limit: limit) = f(); use(table[limit]);",
            "int? limit; use(table[limit]);",
            "List<int> limit = xs; use(table[limit]);",
            "use(limit: 5);",
            "try { } catch (limit) { use(table[limit]); }",
            "try { } on E catch (e, limit) { use(table[limit]); }",
        ],
    },
    Language {
        file: "a.scala",
        source: "object A {\n val limit = 5\n val table = List(1)\n def taken(xs: List[Int], n: Int): Any = {\n  BODY\n  null\n }\n}\n",
        reads: &[
            "use(table(limit))",
            "for (i <- 0 until limit) { }",
            "use(n, limit)",
            r#"val s = s"$limit""#,
        ],
        others: &[
            "val limit = n; use(table(limit))",
            "val (a, limit) = f(); use(table(limit) + limit)",
            "for (limit <- xs) use(limit)",
            "for ((a, limit) <- xs) use(limit)",
            "xs.foreach(limit => use(limit))",
            "xs.reduce((a, limit) => a + limit)",
            "xs.foreach { case (a, limit) => use(limit) }",
            "n match { case limit => use(limit) }",
            "n match { case Some(limit) => use(limit) }",
            "use(limit = 5)",
            "for { a <- xs; limit = a } yield limit",
        ],
    },
    Language {
        file: "a.c",
        source: "static const int limit = 5;\nstatic int table[2];\nint taken(int *xs, int n) {\n  BODY\n  return 0;\n}\n",
        reads: &[
            "use(table[limit]);",
            "int m = n * limit;",
            "int m = xs->flags & limit;",
            "static limit_t x; use(limit);",
            "put(xs, PRE limit);",
            "int a[limit];",
            "for (int i = 0; i < limit; i++) { }",
            "int a = n > 0 ? limit : 2;",
            "use(n, limit);",
            "if (limit) return 1;",
            "use(n * limit);",
            "return -limit;",
        ],
        others: &[
            "int limit = n; use(table[limit]);",
            "int a = 1, limit; use(table[limit]);",
            "int a, *limit, c; use(table[limit]);",
            "int *limit = xs; use(limit[0]);",
            "struct row *limit = f(); use(limit[0]);",
            "int limit[4]; use(limit[0]);",
            "for (size_t limit = 0; limit < n; limit++) use(table[limit]);",
            "use(xs->limit, x.limit);",
            "struct row r = { .limit = 4 };",
            "goto limit; limit: return 1;",
            "int (*limit)(int) = f; use(table[limit]);",
        ],
    },
    Language {
        file: "a.cpp",
        source: "constexpr int limit = 5;\nstatic int table[2];\nint taken(std::vector<int> xs, int n) {\n  BODY\n  return 0;\n}\n",
        reads: &[
            "use(table[limit]);",
            "int a[limit];",
            "const int m = n * limit;",
            "int n2 = 1; { int q; } use(limit);",
            "for (int i = 0; i < limit; i++) { }",
            "std::array<int, limit> a;",
            "use(n, limit);",
            "if (limit) return 1;",
            "use(n * limit);",
            "std::cout << limit;",
        ],
        others: &[
            "auto limit = n; use(table[limit]);",
            "auto [a, limit] = f(); use(table[limit]);",
            "const auto &[a, limit] = f(); use(table[limit]);",
            "for (auto &limit : xs) use(table[limit]);",
            "for (auto &[a, limit] : xs) use(table[limit]);",
            "auto g = [](int limit) { return table[limit]; };",
            "auto g = [limit = n]() { return table[limit]; };",
            "std::vector<int> limit = xs; use(limit[0]);",
            "std::vector<int> &limit = xs; use(limit[0]);",
            "foo::limit(3); use(foo::limit);",
            "int limit{4}; use(table[limit]);",
            r#"std::string limit("a"); use(table[limit]);"#,
            "int a = 1, limit; use(table[limit]);",
            "try { } catch (const E &limit) { use(table[limit]); }",
        ],
    },
    Language {
        file: "a.php",
        source: "<?php\nconst limit = 5;\nclass Limits {\n  const top = 1;\n  const limit = 2;\n  function taken($xs, $n) {\n    BODY\n    return null;\n  }\n}\n",
        reads: &[
            "return $n > limit;",
            "switch ($n) { case limit: return 1; }",
            "for ($i = 0; $i < limit; $i++) { }",
            "return $xs[limit];",
            "return $n > 0 ? limit : 2;",
            "return $n > self::limit;",
            "return $n > static::limit;",
            "return [Limits::limit => 1];",
            "return match ($n) { Limits::limit => 1 };",
        ],
        others: &[
            "$limit = $n; return $limit;",
            "return $this->limit;",
            "return $xs->limit(1);",
            "return f(limit: 5);",
            "return self::$limit;",
            "return Limits::limit();",
            "# reads limit\n",
            "return 'limit';",
            "return function (limit $row) { };",
            "return new limit;",
        ],
    },
];

/// Statements whose `show` answer is not `expected` about a use of `limit`.
fn wrong(
    language: &Language,
    statements: &[&str],
    expected: bool,
) -> Result<Vec<String>, Box<dyn Error>> {
    let root = support::exclusive_dir("value-reads")?;
    for (index, statement) in statements.iter().enumerate() {
        let case = root.join(format!("case{index}"));
        fs::create_dir_all(&case)?;
        fs::write(
            case.join(language.file),
            language.source.replace("BODY", statement),
        )?;
    }
    let mut found = Vec::new();
    for (index, statement) in statements.iter().enumerate() {
        let case = root.join(format!("case{index}"));
        let output = support::command(BINARY, &root)
            .args(["show", "taken", "-C"])
            .arg(&case)
            .output()?;
        assert!(output.status.success(), "{statement}: {output:?}");
        let used = String::from_utf8(output.stdout)?.lines().any(|line| {
            line.trim_start()
                .strip_prefix("> ")
                .and_then(|line| line.split_whitespace().next())
                .is_some_and(|name| name == "limit" || name.ends_with(".limit"))
        });
        if used != expected {
            found.push(format!("{}: {statement}", language.file));
        }
    }
    fs::remove_dir_all(root)?;
    Ok(found)
}

#[test]
fn every_expression_reads_the_constant() -> TestResult {
    let mut missed = Vec::new();
    for language in LANGUAGES {
        missed.extend(wrong(language, language.reads, true)?);
    }
    assert_eq!(missed, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_local_or_an_argument_name_is_no_read() -> TestResult {
    let mut false_uses = Vec::new();
    for language in LANGUAGES {
        false_uses.extend(wrong(language, language.others, false)?);
    }
    assert_eq!(false_uses, Vec::<String>::new());
    Ok(())
}

#[test]
fn an_enum_case_and_an_inherited_constant_lead_to_their_declaration() -> TestResult {
    let root = support::exclusive_dir("value-reads")?;
    fs::write(
        root.join("a.php"),
        "<?php\nclass Base { const TOP = 1; }\nclass Kid extends Base {\n  function own() { return self::TOP; }\n  function late() { return static::TOP; }\n}\nenum Suit { case Hearts; case Spades; }\nfunction red($suit) { return $suit === Suit::Hearts; }\n",
    )?;
    let uses = |name: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?
            .lines()
            .filter(|line| line.starts_with("> "))
            .map(str::to_owned)
            .collect())
    };
    assert_eq!(uses("own")?, ["> Base.TOP a.php:2 uses"]);
    // A subclass may answer instead, so the late binding is inferred.
    assert_eq!(uses("late")?, ["> Base.TOP a.php:2 uses?"]);
    assert!(uses("red")?.contains(&"> Suit.Hearts :7 uses".to_owned()));
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Files, then the constant of a type and the functions that read it. Every other function of
/// the files spells its name without reading it.
type Members = (
    &'static [(&'static str, &'static str)],
    &'static str,
    &'static [&'static str],
);

const MEMBERS: &[Members] = &[
    (
        &[
            (
                "limits.ts",
                "export class Limits {\n  static readonly MAX = 5;\n  own(n: number) { return n > Limits.MAX; }\n}\nexport function bare(n: any) { use(MAX); return MAX(n); }\n",
            ),
            (
                "use.ts",
                "import { Limits } from \"./limits\";\nfunction other(n: number) { return n > Limits.MAX; }\nfunction index(n: number[]) { return n[Limits.MAX]; }\nfunction shadow(Limits: any) { return Limits.MAX; }\n",
            ),
        ],
        "Limits.MAX",
        &["Limits.own", "other", "index"],
    ),
    (
        &[
            (
                "color.ts",
                "export enum Color { Red = \"r\", Green }\nfunction same(c: Color) { switch (c) { case Color.Green: return 1; } }\nfunction bare(c: any) { return c === Green; }\n",
            ),
            (
                "use.ts",
                "import { Color } from \"./color\";\nfunction other(c: Color) { return c === Color.Green; }\nfunction red(c: Color) { return c === Color.Red; }\n",
            ),
        ],
        "Color.Green",
        &["same", "other"],
    ),
    (
        &[(
            "limits.js",
            "class Limits {\n  static low = 1;\n  own(n) { return n > Limits.low; }\n}\nfunction other(n) { return n > Limits.low; }\nfunction bare(n) { use(low); return low(n); }\n",
        )],
        "Limits.low",
        &["Limits.own", "other"],
    ),
    // Solidity makes a getter for every public state variable.
    (
        &[(
            "token.sol",
            "contract Token {\n  uint256 public total;\n}\ncontract Other { uint256 public total; }\ncontract Use {\n  function other(address at) public view returns (uint256) { return Token(at).total(); }\n  function third(Other at) public view returns (uint256) { return at.total(); }\n}\n",
        )],
        "Token.total",
        &["Use.other"],
    ),
];

#[test]
fn a_constant_of_a_type_is_read_behind_the_type() -> TestResult {
    for (files, constant, readers) in MEMBERS {
        let root = support::exclusive_dir("value-reads")?;
        for (name, text) in *files {
            fs::write(root.join(name), text)?;
        }
        let output = support::command(BINARY, &root)
            .args(["show", constant, "-C"])
            .arg(&root)
            .output()?;
        let card = String::from_utf8(output.stdout)?;
        let mut found: Vec<&str> = card
            .lines()
            .filter_map(|line| line.strip_prefix("< ")?.split(' ').next())
            .collect();
        found.sort_unstable();
        let mut want = readers.to_vec();
        want.sort_unstable();
        assert_eq!(found, want, "{constant} in {}\n{card}", files[0].0);
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
