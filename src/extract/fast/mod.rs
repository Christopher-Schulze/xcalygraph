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
#[allow(clippy::expect_used)]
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
            let only_fast = fast.iter().find(|item| !engine.contains(item));
            let only_engine = engine.iter().find(|item| !fast.contains(item));
            return Some(format!(
                "{name}: len {} (fast) != {} (engine); only-fast {:?}; only-engine {:?}",
                fast.len(),
                engine.len(),
                only_fast,
                only_engine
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
        let (pack, _, _) = super::super::lang::lookup_for_source(FileType::Go, path, Some(source))
            .expect("Go pack");
        match go::extract(path, source, false, true, &pack.hooks) {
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
        "package p\nfunc f() { switch blob[i] { case 1: sink() } }\nvar blob []byte\nvar i int\nfunc sink() {}\n",
        "package p\nfunc f() { x := []T{{A: 1}, {A: 2}}; m := map[string]T{\"k\": {A: 3}}; _, _ = x, m }\ntype T struct{ A int }\n",
        "package p\nfunc f() { x := make(modelTypeSet, 3); y := new(big.Int); z := new(T); _, _, _ = x, y, z }\ntype modelTypeSet map[string]bool\ntype T struct{}\n",
        "package p\nfunc f() { sink(t.ephemeral[in.P1][in.P2]); sink(a[i][j]); _ = a.b[c.d](1) }\nvar t T\nvar in U\nvar a []int\nvar i, j int\ntype T struct{ ephemeral map[int]int }\ntype U struct{ P1, P2 int }\nfunc sink(x any) {}\n",
        "package p\nfunc (NodeTag[T]) M() {}\nfunc (*NodeTag[T]) N() {}\ntype NodeTag[T any] struct{}\n",
        "package p\nfunc f() { _ = reflect.TypeFor[T]().Name(); _ = pkg.F[int](y) }\nvar y int\ntype T struct{}\n",
        "package p\nfunc f() {\nvar o T\no.X = new(int32)\n*o.X = 1\n}\ntype T struct{ X *int32 }\n",
        "package p\nfunc f() { count += x; count++; for i := 0; i < 3; i++ { sink(i) } }\nvar x, count int\nfunc sink(a any) {}\n",
        "package p\nfunc f() { for range xs { sink() }; for i := range xs { sink(i) } }\nvar xs []int\nfunc sink(a ...any) {}\n",
        "package p\nfunc f() { g := T{X: 1}; _ = g; h := makeT(); _ = h; sink(g, h) }\ntype T struct{ X int }\nfunc sink(a, b any) {}\nfunc makeT() T { return T{} }\n",
        "package p\nimport \"os\"\nfunc f() { _ = os.Getenv(\"HOME\"); _, _ = os.LookupEnv(\"PATH\") }\n",
        "package p\n// Doc for F.\nfunc F() {\n// inside\nx := 1\n_ = x\n}\n",
        "package p\nfunc F[T any, U comparable](a T, b U) (T, U) { return a, b }\n",
        "package p\nfunc f() { m := map[string]int{\"k\": 1}; _ = m[\"k\"]; l := []int{1, 2}; _ = l }\n",
        "package p\nfunc f(ch chan int) { go func() { ch <- 1 }(); defer func() {}(); <-ch }\n",
        "package p\nfunc f() error { err := g(); if err != nil { return err }; return h }\nfunc g() error { return nil }\nvar h error\n",
        "package p\ntype S struct{}\nfunc (S) M() {}\nvar _ = S{}.M\nvar fnv func() = S{}.M\n",
        "package p\n// Doc for T.\ntype T struct{}\n",
        "package p\nconst (\nA = iota\nB\nC\n)\n",
        "package p\nfunc f(n ...any) { sink(n); _ = n }\nfunc sink(a any) {}\n",
        "package p\nfunc f() {\nvar (\nx int\n)\nsink(x)\n_ = x\n}\nfunc sink(a any) {}\n",
        "package p\nfunc f(v int) { switch v { case 1: var op string; sink(op); op = \"a\"; _ = op } }\nfunc sink(a any) {}\n",
        "package p\nfunc f() { _ = []byte(anchor); sink(anchor); _ = T(anchor) }\nvar anchor string\ntype T int\nfunc sink(a any) {}\n",
        "package p\nvar V = []byte{1, 2}\nvar W = T{}\ntype T struct{}\n",
        "package p\nfunc f() { _ = id[int](anchor); sink(anchor) }\nvar anchor string\nfunc id[T any](v T) T { return v }\nfunc sink(a any) {}\n",
        "package p\nfunc f() { _ = conn.QueryRowContext(ctx, \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\") }\nvar conn C\nvar ctx any\ntype C struct{}\nfunc (C) QueryRowContext(a any, b string) any { return nil }\n",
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
        let (pack, _, _) =
            super::super::lang::lookup_for_source(FileType::Go, "bad.go", None).expect("Go pack");
        for source in invalid {
            assert!(
                go::extract("bad.go", source, false, true, &pack.hooks).is_none(),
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
        let mut bail_coverage: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut bail_log: Vec<String> = Vec::new();
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            match check(&name, &source) {
                Ok(true) => matched += 1,
                Ok(false) => {
                    bailed += 1;
                    let engine = engine_parsed(&name, &source);
                    *bail_coverage
                        .entry(format!("{:?}", engine.facts.coverage))
                        .or_insert(0) += 1;
                    if engine.facts.coverage == crate::domain::facts::Coverage::Complete
                        && bail_log.len() < 15
                    {
                        bail_log.push(format!("{} ({} bytes)", name, source.len()));
                    }
                }
                Err(diff) => diffs.push(diff),
            }
        }
        let mut coverage_rows: Vec<(&String, &usize)> = bail_coverage.iter().collect();
        coverage_rows.sort();
        eprintln!(
            "go differential: {} files, {} identical, {} bail ({:.1}%), {} diffs\nbail by engine coverage: {}\nbail sample (engine Complete):\n{}",
            files.len(),
            matched,
            bailed,
            bailed as f64 * 100.0 / files.len().max(1) as f64,
            diffs.len(),
            coverage_rows
                .iter()
                .map(|(coverage, count)| format!("{coverage}={count}"))
                .collect::<Vec<_>>()
                .join(", "),
            bail_log.join("\n")
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    /// Mutation differential: every truncation and single-byte deletion of every
    /// fixture, plus sampled brace insertions, must bail or match the engine
    /// exactly. Invalid-code agreement is the hard half of fact identity: the skim
    /// may never accept a mutation the engine's error recovery shapes differently.
    #[test]
    fn differential_oracle_mutations() {
        let mut diffs = Vec::new();
        let mut checked = 0usize;
        let mut identical = 0usize;
        for (index, source) in FIXTURES.iter().enumerate() {
            let bytes = source.as_bytes();
            let mut mutants: Vec<(String, Vec<u8>)> = Vec::new();
            for end in 0..=bytes.len() {
                mutants.push((format!("trunc@{end}"), bytes[..end].to_vec()));
            }
            for at in 0..bytes.len() {
                let mut mutant = bytes.to_vec();
                mutant.remove(at);
                mutants.push((format!("del@{at}"), mutant));
            }
            for at in (0..bytes.len()).step_by(5) {
                for brace in *b"{}" {
                    let mut mutant = bytes.to_vec();
                    mutant.insert(at, brace);
                    mutants.push((format!("ins{}@{at}", brace as char), mutant));
                }
            }
            eprintln!("mutations fixture {index}: {} mutants", mutants.len());
            for (desc, mutant) in &mutants {
                checked += 1;
                match check("mutant.go", mutant) {
                    Ok(true) => identical += 1,
                    Ok(false) => {}
                    Err(diff) => diffs.push(format!("fixture {index} {desc}: {diff}")),
                }
            }
        }
        eprintln!("mutations: {checked} checked, {identical} identical, rest bailed");
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    /// Paired single-thread extraction throughput on the frozen sqlc Go corpus:
    /// fast skim vs tree-sitter engine over the same bytes, best of 3 rounds.
    #[test]
    #[ignore = "throughput measurement"]
    fn go_throughput_paired() {
        let files = corpus_go_files();
        let mut sources: Vec<(String, Vec<u8>)> = Vec::new();
        let mut total = 0usize;
        for path in &files {
            if let Ok(source) = std::fs::read(path) {
                total += source.len();
                sources.push((path.to_string_lossy().into_owned(), source));
            }
        }
        let (pack, _, _) =
            super::super::lang::lookup_for_source(FileType::Go, "x.go", None).expect("Go pack");
        let run = |fast: bool| -> f64 {
            let start = std::time::Instant::now();
            for (path, source) in &sources {
                if fast {
                    std::hint::black_box(go::extract(path, source, false, true, &pack.hooks));
                } else {
                    std::hint::black_box(engine_parsed(path, source));
                }
            }
            start.elapsed().as_secs_f64()
        };
        let mut fast_best = f64::MAX;
        let mut engine_best = f64::MAX;
        for _ in 0..3 {
            fast_best = fast_best.min(run(true));
            engine_best = engine_best.min(run(false));
        }
        let mb = total as f64 / 1e6;
        eprintln!("go throughput: {} files, {mb:.2} MB", sources.len());
        eprintln!("fast  : {fast_best:.3}s ({:.1} MB/s)", mb / fast_best);
        eprintln!("engine: {engine_best:.3}s ({:.1} MB/s)", mb / engine_best);
        eprintln!("ratio : {:.1}x", engine_best / fast_best);
    }
}
