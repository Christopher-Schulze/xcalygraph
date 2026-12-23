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
            "use(this.limit);",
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
            "use(xs.limit);",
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
    Language {
        file: "a.ml",
        source: "let limit = 5\nlet table = [|1|]\nlet taken xs n =\n  BODY\n",
        reads: &[
            "n > limit",
            "n * limit + 1",
            "match n with x when x = limit -> 1 | _ -> 2",
            "for i = 0 to limit do use i done",
            "table.(limit)",
            "use ~limit n",
            "{ limit; size = n }",
        ],
        others: &[
            "let limit = n in table.(limit)",
            "let (a, limit) = f () in table.(limit)",
            "List.map (fun limit -> table.(limit)) xs",
            "match n with limit -> table.(limit)",
            "match n with Some limit -> table.(limit) | None -> 0",
            "match xs with { limit; _ } -> table.(limit)",
            "for limit = 0 to n do use table.(limit) done",
            "use ~limit:5 n",
            "xs.limit",
            "{ limit = 5 }",
        ],
    },
    Language {
        file: "a.pas",
        source: "unit A;\ninterface\nconst limit = 5;\nvar table: array[0..9] of Integer;\nimplementation\nprocedure taken(xs: TRow; n: Integer);\nBODY\nend;\nend.\n",
        reads: &[
            "begin if n > LIMIT then use(1);",
            "var i: Integer; begin i := n * Limit + 1;",
            "begin case n of limit: use(1); end;",
            "var i: Integer; begin for i := 0 to limit do use(i);",
            "begin use(table[limit]);",
            "begin SetLength(table, limit);",
            "var t: array[0..limit] of Integer; begin use(t);",
        ],
        others: &[
            "var limit: Integer; begin use(table[limit]);",
            "var a, Limit: Integer; begin use(table[LIMIT]);",
            "begin use(xs.limit);",
            "begin var limit := n; use(table[limit]);",
        ],
    },
    Language {
        file: "A.vb",
        source: "Module A\n Const limit As Integer = 5\n Function taken(xs As Row, n As Integer) As Integer\n  BODY\n  Return 0\n End Function\nEnd Module\n",
        reads: &[
            "If n > LIMIT Then Return 1",
            "Dim x = n * Limit + 1",
            "For i = 0 To limit\n   G(i)\n  Next",
            "While n < limit\n   n += 1\n  End While",
            "Return limit",
        ],
        others: &[
            "Dim limit = n\n  Return G(limit)",
            "Dim LIMIT As Integer = 3\n  Return limit + 1",
            "For Each limit In xs\n   G(limit)\n  Next",
            "Return xs.limit",
            "G(limit:=5)",
        ],
    },
    Language {
        file: "a.m",
        source: "#import <Foundation/Foundation.h>\nstatic const int limit = 5;\nstatic int table[9];\nint taken(NSArray *xs, int n) {\n  BODY\n  return 0;\n}\n",
        reads: &[
            "if (n > limit) return 1;",
            "switch (n) { case limit: return 1; }",
            "for (int i = 0; i < limit; i++) use(i);",
            "return table[limit];",
            "int y[limit];",
            "[self run:(n + limit) * 2];",
        ],
        others: &[
            "int limit = n; return table[limit];",
            "int a = 1, *limit = xs; return table[*limit];",
            "for (id limit in xs) { use(table[limit]); }",
            "[xs map:^(int limit) { return table[limit]; }];",
            "return xs.limit;",
            "return [xs limit];",
            "return xs->limit;",
        ],
    },
    Language {
        file: "a.lisp",
        source: "(defconstant limit 5)\n(defun taken (xs n)\n  BODY)\n",
        reads: &[
            "(> n limit)",
            "(+ (* n LIMIT) 1)",
            "(dotimes (i limit) (use i))",
            "(aref xs limit)",
            "(make-array limit)",
        ],
        others: &["(use 'limit)", "(use :limit 5)", "(use #'limit)"],
    },
    Language {
        file: "a.lua",
        source: "local limit = 5\nlocal rows = { 1 }\nfunction taken(xs, n)\n  BODY\nend\n",
        reads: &[
            "return n > limit",
            "for i = 1, limit do use(i) end",
            "return rows[limit]",
            "use(limit)",
            "return { [limit] = 1 }",
            "return { limit }",
            "return function() return limit + n end",
        ],
        others: &[
            "local limit = n; return rows[limit]",
            "local a, limit = f(); return rows[limit]",
            "for limit = 1, n do use(rows[limit]) end",
            "for _, limit in pairs(xs) do use(rows[limit]) end",
            "return function(limit) return rows[limit] end",
            "return xs.limit",
            "return xs:limit()",
            "return { limit = 1 }",
            "goto limit ::limit::",
        ],
    },
    Language {
        file: "a.zig",
        source: "const limit: u32 = 5;\nvar rows = [_]u32{ 1, 2 };\nfn taken(xs: Row, n: u32) u32 {\n  BODY\n  return 0;\n}\n",
        reads: &[
            "if (n > limit) return 1;",
            "switch (n) { limit => return 1, else => {} }",
            "for (0..limit) |i| { use(i); }",
            "return rows[limit];",
            "var y: [limit]u8 = undefined; _ = &y;",
            "_ = limit;",
            "return Row{ .size = limit };",
        ],
        others: &[
            "for (rows) |limit| { use(rows[limit]); }",
            "if (xs.next()) |limit| { use(rows[limit]); }",
            "return xs.limit;",
            "use(.limit);",
            "return Row{ .limit = 5 };",
            "return error.limit;",
        ],
    },
    Language {
        file: "a.R",
        source: "limit <- 5\nrows <- c(1, 2)\ntaken <- function(xs, n) {\n  BODY\n}\n",
        reads: &[
            "n > limit",
            "for (i in 1:limit) use(i)",
            "rows[limit]",
            "use(limit = limit)",
            "limit -> y",
            "sapply(xs, function(x) x + limit)",
        ],
        others: &[
            "limit <- n; rows[limit]",
            "n -> limit; rows[limit]",
            "for (limit in xs) use(rows[limit])",
            "sapply(xs, function(limit) rows[limit])",
            "xs$limit",
            "use(limit = 5)",
        ],
    },
    Language {
        file: "a.f90",
        source: "module a\n integer, parameter :: limit = 5\n integer :: rows(9)\ncontains\n subroutine taken(xs, n)\n  BODY\n end subroutine\nend module\n",
        reads: &[
            "integer :: n\n  if (n > LIMIT) return",
            "integer :: i\n  do i = 1, limit\n  end do",
            "integer :: y(limit)",
            "character(len=limit) :: y",
            "call use(rows(limit))",
            "call use(limit=limit)",
        ],
        others: &[
            "integer :: limit\n  call use(rows(limit))",
            "integer :: a, Limit = 3\n  call use(rows(limit))",
            "call use(xs%limit)",
            "call use(limit=5)",
            "real(limit) :: y",
            "real(kind=limit) :: y",
        ],
    },
    Language {
        file: "a.ps1",
        source: "$limit = 5\n$rows = @(1, 2)\nfunction taken($xs, $n) {\n  BODY\n}\n",
        reads: &[
            "$n -gt $Limit",
            "foreach ($i in 0..$limit) { $i }",
            "$rows[$limit]",
            "\"at most $limit\"",
            "\"at most ${limit}\"",
            "Use-Row -Limit $limit",
            "$script:limit = 3",
        ],
        others: &[
            "$limit = $n; $rows[$limit]",
            "foreach ($limit in $xs) { $rows[$limit] }",
            "$xs.limit",
            "Use-Row -limit 5",
            "$env:limit",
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
    (
        &[
            (
                "Limits.kt",
                "package app\nobject Limits {\n  val low = 1\n  fun own(n: Int) = n > this.low\n}\nclass Row(val low: Int) {\n  fun bare() = low\n  fun shadow(Limits: Row) = Limits.low\n}\n",
            ),
            (
                "Use.kt",
                "package app\nclass Use {\n  fun other(n: Int) = n > Limits.low\n  fun index(n: IntArray) = n[Limits.low]\n}\n",
            ),
        ],
        "Limits.low",
        &["Limits.own", "Use.other", "Use.index"],
    ),
    (
        &[(
            "Row.kt",
            "package app\nclass Row {\n  val top = 9\n  companion object {\n    val top = 1\n  }\n}\nclass Use {\n  fun other(n: Int) = n > Row.top\n}\nclass Free(val top: Int) { fun bare() = top }\n",
        )],
        "Row.top",
        &["Use.other"],
    ),
    (
        &[(
            "limits.swift",
            "struct Limits {\n  static let MAX = 5\n  let size = 1\n  func own(n: Int) -> Bool { return n > Self.MAX }\n}\nstruct Row {\n  let MAX: Int\n  func bare() -> Int { return self.MAX }\n}\nclass Use {\n  func other(n: Int) -> Bool { return n > Limits.MAX }\n  func index(n: [Int]) -> Int { return n[Limits.MAX] }\n}\n",
        )],
        "Limits.MAX",
        &["Limits.own", "Use.other", "Use.index"],
    ),
    (
        &[(
            "limits.dart",
            "class Limits {\n  static const max = 5;\n  bool own(int n) { return n > max; }\n}\nclass Row {\n  final int max;\n  Row(this.max);\n  int shadow(Row Limits) { return Limits.max; }\n}\nclass Use {\n  bool other(int n) { return n > Limits.max; }\n  int index(List<int> n) { return n[Limits.max]; }\n}\n",
        )],
        "Limits.max",
        &["Limits.own", "Use.other", "Use.index"],
    ),
    (
        &[
            (
                "limits.h",
                "struct Limits {\n  static constexpr int kMax = 5;\n  int size;\n  bool own(int n) { return n > this->kMax; }\n};\n",
            ),
            (
                "use.cpp",
                "#include \"limits.h\"\nstruct Row { int kMax; };\nint index(int *n) { return n[Limits::kMax]; }\nbool other(int n) { return n > Limits::kMax; }\nint third(Row row) { return row.kMax; }\nint far() { return std::Limits::kMax; }\n",
            ),
        ],
        "Limits.kMax",
        &["Limits::own", "index", "other"],
    ),
    (
        &[(
            "limits.py",
            "class Limits:\n    MAX = 5\n    low = 1\n\n    def own(self, n):\n        return n > self.MAX\n\n\ndef other(n):\n    return n[Limits.MAX]\n\n\ndef bare(MAX):\n    return MAX\n\n\ndef shadow(Limits):\n    return Limits.MAX\n",
        )],
        "Limits.MAX",
        &["Limits.own", "other"],
    ),
    (
        &[(
            "limits.rb",
            "class Limits\n  MAX = 5\n  def own(n)\n    n > self.class::MAX\n  end\nend\nclass Row\n  MAX = 6\n  def third(n)\n    n > self.class::MAX\n  end\nend\n",
        )],
        "Limits.MAX",
        &["Limits.own"],
    ),
    (
        &[(
            "limits.groovy",
            "class Limits {\n  static final int MAX = 5\n  boolean own(int n) { return n > this.MAX }\n}\n",
        )],
        "Limits.MAX",
        &["Limits.own"],
    ),
    (
        &[(
            "own.sol",
            "contract Base { uint256 internal total; }\ncontract Token is Base {\n  mapping(address => uint256) rows;\n  function get() public view returns (uint256) { return total; }\n  function add(uint256 n) public { total += n; }\n  function index() public view returns (uint256) { return rows[total]; }\n  function shadow(uint256 total) public pure returns (uint256) { return total; }\n  function local() public pure returns (uint256) { uint256 total = 1; return total; }\n}\n",
        )],
        "Base.total",
        &["Token.get", "Token.add", "Token.index"],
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

/// Inside an object the type of its property leads calls; a parameter of that name hides it.
#[test]
fn a_call_on_a_property_of_an_object_keeps_its_receiver() -> TestResult {
    let root = support::exclusive_dir("value-reads")?;
    fs::write(
        root.join("a.kt"),
        "class Store {\n  fun open() {}\n}\nclass Other {\n  fun open() {}\n}\nobject Registry {\n  val first = Store()\n  fun inside() = first.open()\n  fun hidden(first: Other) = first.open()\n}\n",
    )?;
    let output = support::command(BINARY, &root)
        .args(["show", "Store.open", "-C"])
        .arg(&root)
        .output()?;
    let card = String::from_utf8(output.stdout)?;
    let found: Vec<&str> = card
        .lines()
        .filter_map(|line| line.strip_prefix("< ")?.split(' ').next())
        .collect();
    assert_eq!(found, ["Registry.inside"], "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A Python parameter or local hides the function or class of its name; `global` does not.
#[test]
fn a_python_local_hides_the_definition_of_the_file() -> TestResult {
    let root = support::exclusive_dir("value-reads")?;
    fs::write(
        root.join("a.py"),
        "def run():\n    pass\n\n\ndef given(run):\n    return run\n\n\ndef called(run):\n    return run()\n\n\ndef made():\n    run = open\n    return run()\n\n\ndef changed():\n    global run\n    run()\n    run = None\n\n\ndef real(other):\n    return run()\n",
    )?;
    let output = support::command(BINARY, &root)
        .args(["show", "run", "-C"])
        .arg(&root)
        .output()?;
    let card = String::from_utf8(output.stdout)?;
    let mut found: Vec<&str> = card
        .lines()
        .filter_map(|line| line.strip_prefix("< ")?.split(' ').next())
        .collect();
    found.sort_unstable();
    assert_eq!(found, ["changed", "real"], "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn an_ocaml_name_leads_to_the_definition_above_it() -> TestResult {
    let root = support::exclusive_dir("ocaml-order")?;
    let tree = root.join("tree");
    fs::create_dir_all(&tree)?;
    fs::write(
        tree.join("a.ml"),
        "let row = 1\nlet early = use row\nlet row = row + 1\nlet late = use row\nmodule Raw = struct\n  let row = 3\n  let inner = use row\nend\nlet last = use row\n",
    )?;
    for (name, line) in [("early", 1), ("late", 3), ("inner", 6), ("last", 3)] {
        let output = support::command(BINARY, &root)
            .args(["show", name, "-C"])
            .arg(&tree)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        let uses: Vec<&str> = text.lines().filter(|line| line.starts_with("> ")).collect();
        assert_eq!(uses.len(), 1, "{name}: {text}");
        assert!(uses[0].contains(&format!(":{line} uses")), "{name}: {text}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_type_argument_in_visual_basic_declares_nothing() -> TestResult {
    let root = support::exclusive_dir("vb-type-argument")?;
    let tree = root.join("tree");
    fs::create_dir_all(&tree)?;
    fs::write(
        tree.join("Row.vb"),
        "Public Class Row\n Public Sub Open()\n End Sub\nEnd Class\n",
    )?;
    fs::write(
        tree.join("A.vb"),
        "Public Class A : Implements ITaker(Of Page), ITaker(Of Row)\n Private Function Taken(n As Integer) As (Date, List(Of Row))\n  Return Json.Read(Of Row)(n)\n End Function\nEnd Class\n",
    )?;
    let output = support::command(BINARY, &root)
        .args(["show", "Taken", "-C"])
        .arg(&tree)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.lines().any(|line| line.starts_with("> Row Row.vb:1")),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
