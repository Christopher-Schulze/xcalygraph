//! Fast fact extractors (TASK 227): hand-written token skims that produce the same `Parsed`
//! as the tree-sitter engine, or bail so the engine runs unchanged. Fact identity is the
//! contract: a skim result must be byte-identical to the engine result (facts, spans,
//! coverage, identities); anything else is a bug fixed at its syntax rule, never by a
//! per-name list. The differential oracle in `tests` proves identity over fixtures here in
//! the gate (small fixed sample) and over the frozen corpora with `--ignored` (in
//! `test.sh --all`).

pub mod go;
pub mod lexer;

#[cfg(all(test, feature = "lang-go"))]
mod tests {
    use super::go;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};

    /// The engine side of the oracle, mirroring the dispatch for a Src-role Go file:
    /// grammar pack plus the SQL post-parse, before the shared tails (terms, doc, lines)
    /// that production applies to both paths alike.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            super::super::lang::lookup_for_source(FileType::Go, path, Some(source))
                .expect("Go pack");
        let post_parse = Some(super::super::sql::post_parse as engine::PostParse);
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            post_parse,
        )
    }

    fn vec_diff<T: PartialEq + std::fmt::Debug>(
        name: &str,
        fast: &[T],
        engine: &[T],
    ) -> Option<String> {
        if fast.len() != engine.len() {
            return Some(format!(
                "{name}: len {} (fast) != {} (engine)",
                fast.len(),
                engine.len()
            ));
        }
        fast.iter()
            .zip(engine)
            .position(|(a, b)| a != b)
            .map(|index| {
                format!(
                    "{name}[{index}]: fast {:?} != engine {:?}",
                    fast[index], engine[index]
                )
            })
    }

    /// First differing field between the fast and engine facts, for oracle reports.
    fn first_difference(fast: &Parsed, engine: &Parsed) -> Option<String> {
        let (a, b) = (&fast.facts, &engine.facts);
        if a.coverage != b.coverage {
            return Some(format!(
                "coverage: fast {:?} != engine {:?}",
                a.coverage, b.coverage
            ));
        }
        if a.package != b.package {
            return Some(format!(
                "package: fast {:?} != engine {:?}",
                a.package, b.package
            ));
        }
        if a.lines != b.lines {
            return Some(format!("lines: fast {} != engine {}", a.lines, b.lines));
        }
        if a.doc != b.doc {
            return Some(format!("doc: fast {:?} != engine {:?}", a.doc, b.doc));
        }
        if a.entry != b.entry {
            return Some(format!("entry: fast {} != engine {}", a.entry, b.entry));
        }
        if let Some(diff) = vec_diff("symbols", &a.symbols, &b.symbols) {
            return Some(diff);
        }
        if let Some(diff) = vec_diff("imports", &a.imports, &b.imports) {
            return Some(diff);
        }
        if let Some(diff) = vec_diff("refs", &a.refs, &b.refs) {
            return Some(diff);
        }
        if let Some(diff) = vec_diff("bindings", &a.bindings, &b.bindings) {
            return Some(diff);
        }
        if let Some(diff) = vec_diff("envs", &a.envs, &b.envs) {
            return Some(diff);
        }
        if let Some(diff) = vec_diff("fields", &a.fields, &b.fields) {
            return Some(diff);
        }
        if let Some(diff) = vec_diff("go_embeds", &a.go_embeds, &b.go_embeds) {
            return Some(diff);
        }
        if fast.spans != engine.spans {
            return Some(format!(
                "spans: len {} (fast) != {} (engine)",
                fast.spans.len(),
                engine.spans.len()
            ));
        }
        if fast.incomplete != engine.incomplete {
            return Some(format!(
                "incomplete: fast {} != engine {}",
                fast.incomplete, engine.incomplete
            ));
        }
        None
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let engine = engine_parsed(path, source);
        match go::extract(path, source, false, true) {
            None => Ok(false),
            Some(fast) => match first_difference(&fast, &engine) {
                None => Ok(true),
                Some(diff) => Err(format!("{path}: {diff}")),
            },
        }
    }

    const FIXTURES: &[&str] = &[
        "package p\nfunc F() {}\n",
        "package p\nimport \"fmt\"\nvar _ = fmt.Sprint\nfunc F() { fmt.Println(1) }\n",
        "package p\nimport (\n\"os\"\n. \"strings\"\nalias \"net/http\"\n_ \"embed\"\n)\nvar _ = os.Getenv\n",
        "package p\ntype T struct { X int; string; *U }\ntype U struct{}\n",
        "package p\ntype I interface { M(int) string; N(); io.Reader }\n",
        "package p\ntype A = int\ntype B []string\ntype C map[string]func() error\ntype D chan<- int\n",
        "package p\nfunc (t T) M(x int) (string, error) { return \"\", nil }\ntype T struct{}\n",
        "package p\nfunc (t *Box[T]) Get() T { return t.V }\ntype Box[T any] struct { V T }\n",
        "package p\nconst ( A = iota; B )\nvar X, Y = 1, 2\nfunc f() { var z string; z = \"a\" }\n",
        "package p\nfunc f(xs []int) int { s := 0; for _, v := range xs { s += v }; return s }\n",
        "package p\nfunc f() { g := T{X: 1}; _ = g; h := makeT(); _ = h; sink(g, h) }\ntype T struct{ X int }\nfunc sink(a, b any) {}\nfunc makeT() T { return T{} }\n",
        "package p\nimport \"os\"\nfunc f() { _ = os.Getenv(\"HOME\"); _, _ = os.LookupEnv(\"PATH\") }\n",
        "package p\n// Doc for F.\nfunc F() {\n// inside\nx := 1\n_ = x\n}\n",
        "package p\nfunc F[T any, U comparable](a T, b U) (T, U) { return a, b }\n",
        "package p\nfunc f() { m := map[string]int{\"k\": 1}; _ = m[\"k\"]; l := []int{1, 2}; _ = l }\n",
        "package p\nfunc f(ch chan int) { go func() { ch <- 1 }(); defer func() {}(); <-ch }\n",
        "package p\nfunc f() error { err := g(); if err != nil { return err }; return h }\nfunc g() error { return nil }\nvar h error\n",
        "package p\ntype S struct{}\nfunc (S) M() {}\nvar _ = S{}.M\nvar fnv func() = S{}.M\n",
    ];

    #[test]
    fn differential_oracle_fixtures() {
        let mut diffs = Vec::new();
        for (index, source) in FIXTURES.iter().enumerate() {
            match check("fixture.go", source.as_bytes()) {
                Ok(_) => {}
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    fn differential_oracle_bails_on_invalid_go() {
        let invalid: &[&[u8]] = &[
            b"package p\nfunc {",
            b"package p\nfunc f() { x := \"open\n}\n",
            b"package p\nfunc f() { x := `open\n}\n",
            b"not go at all {{{",
            b"package p\nfunc f() \xff {}\n",
            b"",
        ];
        for source in invalid {
            assert!(
                go::extract("bad.go", source, false, true).is_none(),
                "must bail on invalid input: {:?}",
                String::from_utf8_lossy(source)
            );
        }
    }

    fn corpus_go_files() -> Vec<std::path::PathBuf> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("research/corpora/sqlc");
        let mut files = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name() != ".git" {
                        walk(&path, out);
                    }
                } else if path.extension().is_some_and(|ext| ext == "go") {
                    out.push(path);
                }
            }
        }
        walk(&root, &mut files);
        files.sort();
        files
    }

    /// Gate sample: the first 48 corpus Go files by path (all of them when the corpus is
    /// smaller). Skips silently when the gitignored corpus is absent.
    #[test]
    fn differential_oracle_corpus_sample() {
        let files = corpus_go_files();
        let mut diffs = Vec::new();
        for path in files.iter().take(48) {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            if let Err(diff) = check(&name, &source) {
                diffs.push(diff);
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    /// Full-corpus oracle with bail-share report: `cargo test -- --ignored differential_oracle_corpus_full`
    /// (the gate's `--all` mode runs it when the corpus is present).
    #[test]
    #[ignore = "full-corpus differential; run through test.sh --all"]
    fn differential_oracle_corpus_full() {
        let files = corpus_go_files();
        assert!(!files.is_empty(), "sqlc corpus absent");
        let mut diffs = Vec::new();
        let mut bailed = 0usize;
        let mut matched = 0usize;
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            match check(&name, &source) {
                Ok(true) => matched += 1,
                Ok(false) => bailed += 1,
                Err(diff) => diffs.push(diff),
            }
        }
        eprintln!(
            "go differential: {} files, {} identical, {} bail ({:.1}%), {} diffs",
            files.len(),
            matched,
            bailed,
            bailed as f64 * 100.0 / files.len().max(1) as f64,
            diffs.len()
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }
}
