//! Fast fact extractors (TASK 227): hand-written token skims that produce the same `Parsed`
//! as the tree-sitter engine, or bail so the engine runs unchanged. Fact identity is the
//! contract: a skim result must be byte-identical to the engine result (facts, spans,
//! coverage, identities); anything else is a bug fixed at its syntax rule, never by a
//! per-name list. The differential oracle in `tests` proves identity over fixtures here in
//! the gate (small fixed sample) and over the frozen corpora with `--ignored` (in
//! `cargo test --locked --bins -- --ignored differential_oracle`).

use crate::domain::filetype::FileType;
use crate::extract::engine::{Hooks, Parsed};

#[cfg(any(
    feature = "lang-dart",
    feature = "lang-groovy",
    feature = "lang-php",
    feature = "lang-scala"
))]
mod assembly;
#[cfg(feature = "lang-bash")]
pub mod bash;
#[cfg(feature = "lang-bash")]
mod bash_tokens;
#[cfg(feature = "lang-bash")]
pub mod bash_variables;
#[cfg(feature = "lang-c")]
pub mod c;
#[cfg(feature = "lang-c")]
mod c_branches;
#[cfg(feature = "lang-c")]
pub mod c_passes;
#[cfg(feature = "lang-c")]
mod c_tokens;
#[cfg(feature = "lang-csharp")]
pub mod csharp;
#[cfg(feature = "lang-csharp")]
pub(in crate::extract) mod csharp_tokens;
#[cfg(feature = "lang-dart")]
pub mod dart;
#[cfg(feature = "lang-dart")]
pub(super) mod dart_tokens;
#[cfg(feature = "lang-elixir")]
pub mod elixir;
#[cfg(feature = "lang-elixir")]
mod elixir_tokens;
#[cfg(feature = "lang-erlang")]
pub mod erlang;
#[cfg(feature = "lang-erlang")]
mod erlang_tokens;
#[cfg(any(feature = "lang-elixir", feature = "lang-julia"))]
mod flat_tree;
#[cfg(feature = "lang-fortran")]
pub mod fortran;
#[cfg(feature = "lang-fortran")]
mod fortran_tokens;
#[cfg(feature = "lang-go")]
pub mod go;
#[cfg(feature = "lang-groovy")]
pub mod groovy;
#[cfg(feature = "lang-groovy")]
pub(super) mod groovy_tokens;
#[cfg(feature = "lang-java")]
pub mod java;
#[cfg(feature = "lang-julia")]
pub mod julia;
#[cfg(feature = "lang-julia")]
pub mod julia_reads;
#[cfg(feature = "lang-julia")]
mod julia_tokens;
#[cfg(feature = "lang-kotlin")]
pub mod kotlin;
pub mod lexer;
#[cfg(feature = "lang-commonlisp")]
pub mod lisp;
#[cfg(feature = "lang-commonlisp")]
mod lisp_tokens;
#[cfg(feature = "lang-lua")]
pub mod lua;
#[cfg(feature = "lang-lua")]
pub(super) mod lua_tokens;
#[cfg(feature = "lang-ocaml")]
pub mod ocaml;
#[cfg(feature = "lang-ocaml")]
mod ocaml_tokens;
#[cfg(feature = "lang-pascal")]
pub mod pascal;
#[cfg(feature = "lang-pascal")]
mod pascal_tokens;
#[cfg(feature = "lang-php")]
pub mod php;
#[cfg(feature = "lang-php")]
mod php_tokens;
#[cfg(feature = "lang-python")]
pub mod python;
#[cfg(feature = "lang-r")]
pub mod r;
#[cfg(feature = "lang-r")]
mod r_tokens;
#[cfg(feature = "lang-ruby")]
pub mod ruby;
#[cfg(feature = "lang-ruby")]
mod ruby_tokens;
#[cfg(feature = "lang-rust")]
pub mod rust;
#[cfg(feature = "lang-scala")]
pub mod scala;
#[cfg(feature = "lang-scala")]
pub(super) mod scala_tokens;
#[cfg(feature = "lang-solidity")]
pub mod solidity;
#[cfg(feature = "lang-solidity")]
mod solidity_tokens;
#[cfg(feature = "lang-swift")]
pub mod swift;
#[cfg(any(
    feature = "lang-fortran",
    feature = "lang-pascal",
    feature = "lang-solidity"
))]
pub mod tree;
#[cfg(feature = "lang-typescript")]
pub mod typescript;
#[cfg(feature = "lang-vbnet")]
pub mod vbnet;
#[cfg(feature = "lang-zig")]
pub mod zig;
#[cfg(feature = "lang-zig")]
mod zig_tokens;

/// The facts of a file whose language has a token reader, or `None` for the engine.
pub fn read(
    file_type: FileType,
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    // Rust and Python have forms of their own under other endings, such as `.pyi`.
    let written = match file_type {
        FileType::Rust => path.ends_with(".rs"),
        FileType::Python => path.ends_with(".py"),
        _ => true,
    };
    let &(_, extract) = READERS
        .iter()
        .find(|(known, _)| *known == file_type)
        .filter(|_| written)?;
    let source = if file_type == FileType::Python {
        source.into()
    } else {
        readable(source)
    };
    extract(path, &source, capture_identities, capture_sql, hooks)
}

type Reader = fn(&str, &[u8], bool, bool, &Hooks) -> Option<Parsed>;

const READERS: &[(FileType, Reader)] = &[
    #[cfg(feature = "lang-go")]
    (FileType::Go, go::extract),
    #[cfg(feature = "lang-rust")]
    (FileType::Rust, rust::extract),
    #[cfg(feature = "lang-python")]
    (FileType::Python, python::extract),
    #[cfg(feature = "lang-typescript")]
    (FileType::TypeScript, typescript::extract),
    #[cfg(feature = "lang-typescript")]
    (FileType::JavaScript, typescript::extract),
    #[cfg(feature = "lang-c")]
    (FileType::C, c::extract),
    #[cfg(feature = "lang-cpp")]
    (FileType::Cpp, c::extract_cpp),
    #[cfg(feature = "lang-bash")]
    (FileType::Bash, bash::extract),
    #[cfg(feature = "lang-php")]
    (FileType::Php, php::extract),
    #[cfg(feature = "lang-java")]
    (FileType::Java, java::extract),
    #[cfg(feature = "lang-erlang")]
    (FileType::Erlang, erlang::extract),
    #[cfg(feature = "lang-kotlin")]
    (FileType::Kotlin, kotlin::extract),
    #[cfg(feature = "lang-csharp")]
    (FileType::CSharp, csharp::extract),
    #[cfg(feature = "lang-dart")]
    (FileType::Dart, dart::extract),
    #[cfg(feature = "lang-lua")]
    (FileType::Lua, lua::extract),
    #[cfg(feature = "lang-zig")]
    (FileType::Zig, zig::extract),
    #[cfg(feature = "lang-swift")]
    (FileType::Swift, swift::extract),
    #[cfg(feature = "lang-ruby")]
    (FileType::Ruby, ruby::extract),
    #[cfg(feature = "lang-elixir")]
    (FileType::Elixir, elixir::extract),
    #[cfg(feature = "lang-julia")]
    (FileType::Julia, julia::extract),
    #[cfg(feature = "lang-scala")]
    (FileType::Scala, scala::extract),
    #[cfg(feature = "lang-groovy")]
    (FileType::Groovy, groovy::extract),
    #[cfg(feature = "lang-ocaml")]
    (FileType::OCaml, ocaml::extract),
    #[cfg(feature = "lang-r")]
    (FileType::R, r::extract),
    #[cfg(feature = "lang-commonlisp")]
    (FileType::Lisp, lisp::extract),
    #[cfg(feature = "lang-solidity")]
    (FileType::Solidity, solidity::extract),
    #[cfg(feature = "lang-pascal")]
    (FileType::Pascal, pascal::extract),
    #[cfg(feature = "lang-fortran")]
    (FileType::Fortran, fortran::extract),
    #[cfg(all(feature = "lang-c", feature = "lang-objc"))]
    (FileType::ObjC, c::extract_objc),
];

/// Bytes of another encoding, as in old comments and texts, stand as `?`, and a byte order mark as
/// blanks; every place stays.
fn readable(source: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    const MARK: &[u8] = b"\xef\xbb\xbf";
    if std::str::from_utf8(source).is_ok() {
        if !source.starts_with(MARK) {
            return source.into();
        }
        let mut bytes = source.to_vec();
        bytes[..MARK.len()].fill(b' ');
        return bytes.into();
    }
    let mut bytes = Vec::with_capacity(source.len());
    for chunk in source.utf8_chunks() {
        bytes.extend_from_slice(chunk.valid().as_bytes());
        bytes.resize(bytes.len() + chunk.invalid().len(), b'?');
    }
    bytes.into()
}

/// One comment's text with its markers removed, per line (mirrors the engine).
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-commonlisp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-fortran",
    feature = "lang-go",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-julia",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-ocaml",
    feature = "lang-pascal",
    feature = "lang-php",
    feature = "lang-r",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-solidity",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
fn strip_comment(text: &str) -> String {
    // Byte-wise twin of the engine's trim chain: every `trim_*_matches` with a
    // string pattern builds a searcher, which dominated doc extraction.
    fn trim_ws(s: &str) -> &str {
        match s.char_indices().find(|&(_, ch)| !ch.is_whitespace()) {
            None => "",
            Some((start, _)) => {
                let end = s[start..]
                    .char_indices()
                    .rev()
                    .find(|&(_, ch)| !ch.is_whitespace())
                    .map_or(start, |(i, ch)| start + i + ch.len_utf8());
                &s[start..end]
            }
        }
    }
    fn strip_rep<'a>(mut s: &'a str, pat: &str) -> &'a str {
        while let Some(rest) = s.strip_prefix(pat) {
            s = rest;
        }
        s
    }
    fn strip_rep_end<'a>(mut s: &'a str, pat: &str) -> &'a str {
        while let Some(rest) = s.strip_suffix(pat) {
            s = rest;
        }
        s
    }
    fn strip_char_rep(mut s: &str, ch: char) -> &str {
        while let Some(rest) = s.strip_prefix(ch) {
            s = rest;
        }
        s
    }
    fn process_line(line: &str) -> &str {
        let s = trim_ws(line);
        let s = strip_rep(s, "///");
        let s = strip_rep(s, "//");
        let s = strip_rep(s, "/**");
        let s = strip_rep(s, "/*");
        let s = strip_rep_end(s, "*/");
        let s = strip_char_rep(s, '*');
        let s = strip_char_rep(s, '#');
        let s = strip_rep(s, "--");
        trim_ws(s)
    }
    let mut out = String::new();
    let mut rest = text;
    let mut first = true;
    while !rest.is_empty() {
        let (line, next) = match rest.find('\n') {
            Some(index) => (&rest[..index], &rest[index + 1..]),
            None => (rest, ""),
        };
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(process_line(line));
        rest = next;
    }
    out
}

/// Where the comments of a file stand.
#[cfg(any(
    feature = "lang-commonlisp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-groovy",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-ocaml",
    feature = "lang-r",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-swift",
    feature = "lang-zig"
))]
fn comments(tokens: &[lexer::Token]) -> Vec<std::ops::Range<usize>> {
    tokens
        .iter()
        .filter(|token| {
            matches!(
                token.kind,
                lexer::Tok::LineComment | lexer::Tok::BlockComment
            )
        })
        .map(|token| token.start as usize..token.end as usize)
        .collect()
}

#[cfg(test)]
thread_local! {
    /// Where the last reader gave its file up.
    static GIVEN_UP: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    /// The last reader took a form of the language that its grammar rejects.
    static BEYOND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Places of references that the grammar loses or cuts in another way.
    static BEYOND_AT: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Forgets what the reader of the file before has noted.
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-commonlisp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-fortran",
    feature = "lang-go",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-julia",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-ocaml",
    feature = "lang-pascal",
    feature = "lang-php",
    feature = "lang-python",
    feature = "lang-r",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-solidity",
    feature = "lang-swift",
    feature = "lang-zig"
))]
fn reader_starts() {
    #[cfg(test)]
    {
        BEYOND.set(false);
        BEYOND_AT.take();
        GIVEN_UP.set(u32::MAX);
    }
}

/// Notes a reference that the grammar loses, so a test does not compare it.
#[cfg(any(
    feature = "lang-c",
    feature = "lang-commonlisp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-fortran",
    feature = "lang-go",
    feature = "lang-groovy",
    feature = "lang-julia",
    feature = "lang-ocaml",
    feature = "lang-pascal",
    feature = "lang-php",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-solidity",
    feature = "lang-swift",
    feature = "lang-zig"
))]
fn beyond_grammar_at(_byte: usize) {
    #[cfg(test)]
    BEYOND_AT.with_borrow_mut(|places| places.push(_byte as u32));
}

/// Notes a valid form that the grammar rejects, so a test does not compare the file.
#[cfg(any(
    feature = "lang-typescript",
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-commonlisp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-fortran",
    feature = "lang-go",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-julia",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-ocaml",
    feature = "lang-pascal",
    feature = "lang-php",
    feature = "lang-python",
    feature = "lang-r",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-solidity",
    feature = "lang-swift",
    feature = "lang-zig"
))]
fn beyond_grammar() {
    #[cfg(test)]
    BEYOND.set(true);
}

/// Notes the byte in front of which a reader stops, for the report of the probe.
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-commonlisp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-fortran",
    feature = "lang-go",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-julia",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-ocaml",
    feature = "lang-pascal",
    feature = "lang-php",
    feature = "lang-python",
    feature = "lang-r",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-solidity",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
fn given_up(_byte: u32) {
    #[cfg(test)]
    GIVEN_UP.set(_byte);
}

#[cfg(all(
    test,
    any(
        feature = "lang-bash",
        feature = "lang-c",
        feature = "lang-commonlisp",
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-elixir",
        feature = "lang-erlang",
        feature = "lang-fortran",
        feature = "lang-go",
        feature = "lang-groovy",
        feature = "lang-java",
        feature = "lang-julia",
        feature = "lang-kotlin",
        feature = "lang-lua",
        feature = "lang-ocaml",
        feature = "lang-pascal",
        feature = "lang-php",
        feature = "lang-python",
        feature = "lang-r",
        feature = "lang-ruby",
        feature = "lang-rust",
        feature = "lang-scala",
        feature = "lang-solidity",
        feature = "lang-swift",
        feature = "lang-typescript",
        feature = "lang-zig"
    )
))]
mod support {
    /// Compares every file with the extension under `READER_PROBE_ROOT` with the engine and prints
    /// the share of bytes read, the differences and the files given up, largest first.
    pub(crate) fn probe(extension: &str, check: fn(&str, &[u8]) -> Result<bool, String>) {
        use rayon::prelude::*;
        let mut pending: Vec<std::path::PathBuf> = std::env::var_os("READER_PROBE_ROOT")
            .map(Into::into)
            .into_iter()
            .collect();
        let mut paths = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path.extension().is_some_and(|found| found == extension) {
                paths.push(path);
            }
        }
        let mut rows: Vec<(usize, String, String)> = paths
            .par_iter()
            .filter_map(|path| {
                let name = path.to_string_lossy().into_owned();
                let written = std::fs::read(path).ok()?;
                let source = super::readable(&written);
                super::GIVEN_UP.set(u32::MAX);
                let verdict = match check(&name, &source) {
                    Ok(true) => String::new(),
                    Ok(false) => {
                        let at = (super::GIVEN_UP.get() as usize).min(source.len());
                        let from = at.saturating_sub(60);
                        let to = (at + 40).min(source.len());
                        let text = |part: &[u8]| {
                            let text = String::from_utf8_lossy(part);
                            text.split_whitespace().collect::<Vec<_>>().join(" ")
                        };
                        format!(
                            "given up: {} >>{}",
                            text(&source[from..at]),
                            text(&source[at..to])
                        )
                    }
                    Err(difference) => difference,
                };
                Some((source.len(), verdict, name))
            })
            .collect();
        rows.sort_by(|a, b| b.cmp(a));
        let bytes = |keep: &dyn Fn(&str) -> bool| -> usize {
            rows.iter()
                .filter(|row| keep(&row.1))
                .map(|row| row.0)
                .sum()
        };
        eprintln!(
            "{extension}: {} files, {} bytes, {} read, {} given up",
            rows.len(),
            bytes(&|_| true),
            bytes(&str::is_empty),
            bytes(&|verdict| verdict.starts_with("given up")),
        );
        for (size, verdict, name) in rows.iter().filter(|row| !row.1.is_empty()) {
            eprintln!("{size} {name}: {verdict}");
        }
    }

    use crate::extract::engine::Parsed;
    use crate::extract::proven::Proof;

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

    /// Every fact that only one side states, one per line: `+` for the reader, `-` for the
    /// engine. Places in lists are left out, since one missing symbol moves all others.
    fn all_differences(fast: &Parsed, engine: &Parsed) -> Option<String> {
        fn lines(parsed: &Parsed) -> Vec<String> {
            let facts = &parsed.facts;
            let place = regex::Regex::new(r"(scope|parent|owner): (Some\(\d+\)|None|\d+), ")
                .map_err(|error| error.to_string());
            let show = |kind: &str, text: String| match &place {
                Ok(place) => format!("{kind} {}", place.replace_all(&text, "")),
                Err(_) => format!("{kind} {text}"),
            };
            let mut lines = vec![show("doc", format!("{:?}", facts.doc))];
            lines.extend(
                facts
                    .symbols
                    .iter()
                    .map(|x| show("symbol", format!("{x:?}"))),
            );
            lines.extend(
                facts
                    .imports
                    .iter()
                    .map(|x| show("import", format!("{x:?}"))),
            );
            lines.extend(facts.refs.iter().map(|x| show("ref", format!("{x:?}"))));
            lines.extend(
                facts
                    .bindings
                    .iter()
                    .map(|x| show("binding", format!("{x:?}"))),
            );
            lines.extend(
                facts
                    .fields
                    .iter()
                    .map(|x| show("fields", format!("{x:?}"))),
            );
            lines.extend(facts.envs.iter().map(|x| show("env", format!("{x:?}"))));
            lines.sort();
            lines
        }
        let (known, stated) = (lines(fast), lines(engine));
        let only = |sign: &str, own: &[String], other: &[String]| -> Vec<String> {
            own.iter()
                .filter(|line| other.binary_search(line).is_err())
                .map(|line| format!("{sign}{line}"))
                .collect()
        };
        let mut rows = only("+", &known, &stated);
        rows.extend(only("-", &stated, &known));
        (!rows.is_empty()).then(|| rows.join("\n"))
    }

    /// First differing field between the fast and engine facts, for oracle reports.
    pub(super) fn first_difference(fast: &Parsed, engine: &Parsed) -> Option<String> {
        let (a, b) = (&fast.facts, &engine.facts);
        if std::env::var_os("READER_PROBE_ROOT").is_some() && a.coverage == b.coverage {
            return all_differences(fast, engine);
        }
        if super::BEYOND.replace(false) {
            return None;
        }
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
        let lost = super::BEYOND_AT.take();
        let common = |refs: &[crate::domain::facts::Ref]| -> Vec<crate::domain::facts::Ref> {
            refs.iter()
                .filter(|reference| !lost.contains(&reference.byte))
                .cloned()
                .collect()
        };
        if let Some(diff) = vec_diff("refs", &common(&a.refs), &common(&b.refs)) {
            return Some(diff);
        }
        // A reference that is not compared moves the places of the others.
        if lost.is_empty()
            && let Some(diff) = vec_diff(
                "julia_builtin_calls",
                &a.julia_builtin_calls,
                &b.julia_builtin_calls,
            )
        {
            return Some(diff);
        }
        if lost.is_empty()
            && let Some(diff) = vec_diff(
                "julia_call_arguments",
                &a.julia_call_arguments,
                &b.julia_call_arguments,
            )
        {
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
            let first = fast
                .spans
                .iter()
                .zip(&engine.spans)
                .find(|(fast, engine)| fast != engine);
            return Some(format!(
                "spans: len {} (fast) != {} (engine); first diff {first:?}",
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
        match (
            &fast.facts.source_identities,
            &engine.facts.source_identities,
        ) {
            (None, None) => {}
            (Some(_), Some(_)) if !lost.is_empty() => {}
            (Some(x), Some(y)) => {
                if let Some(diff) = vec_diff("source_identities", x, y) {
                    return Some(diff);
                }
            }
            (x, y) => {
                return Some(format!(
                    "source_identities presence: fast {} != engine {}",
                    x.is_some(),
                    y.is_some()
                ));
            }
        }
        if fast.identities != engine.identities {
            let index = fast
                .identities
                .iter()
                .zip(engine.identities.iter())
                .position(|(x, y)| x != y)
                .unwrap_or(usize::MIN);
            return Some(format!(
                "identities: len {} (fast) != {} (engine); first diff at {index}: fast {:?} != engine {:?}",
                fast.identities.len(),
                engine.identities.len(),
                fast.identities.get(index),
                engine.identities.get(index),
            ));
        }
        None
    }

    /// Stream the same prefix and replacement cases for Python and Rust.
    #[cfg(any(feature = "lang-python", feature = "lang-rust"))]
    pub(super) fn fixture_mutations(bytes: &[u8], mut check: impl FnMut(&[u8]) -> bool) {
        for keep in [1usize, 3, 7, 16, 40] {
            if !check(&bytes[..bytes.len() * keep / 100]) {
                return;
            }
        }
        let mut variant = bytes.to_vec();
        for pos in (0..bytes.len()).step_by(23) {
            for &byte in b"!\n" {
                variant[pos] = byte;
                if !check(&variant) {
                    return;
                }
            }
            variant[pos] = bytes[pos];
        }
    }

    /// Fixtures that end early, miss a byte or have one more give the engine's facts or a bail.
    /// Inside a word or a run of spaces all places are alike, so each change stands at the edges
    /// and once in the middle.
    pub fn mutations_agree(
        fixtures: &[(&str, &str)],
        inserts: &[u8],
        check: impl Fn(&str, &[u8]) -> Result<bool, String>,
    ) -> Result<(), String> {
        let proof = Proof::of_this_test();
        if proof.holds() {
            eprintln!("mutations: proven before on the same sources");
            return Ok(());
        }
        let (mut checked, mut identical) = (0, 0);
        let mut failures: Vec<String> = Vec::new();
        for (path, source) in fixtures {
            for (text, changed) in sections(path, source, &check) {
                let found = section_agrees(path, text, changed, inserts, &check);
                checked += found.checked;
                identical += found.identical;
                failures.extend(found.failures);
                // One report names several causes.
                if failures.len() >= FAILURES {
                    return Err(failures.join("\n"));
                }
            }
        }
        if !failures.is_empty() {
            return Err(failures.join("\n"));
        }
        eprintln!("mutations: {checked} checked, {identical} identical, rest bailed");
        if identical == 0 {
            return Err("every mutation bailed".to_owned());
        }
        proof.keep();
        Ok(())
    }

    /// A text in parts that stand for themselves, each with the part behind it, and how many bytes
    /// the part itself has. A change is read with its surroundings instead of the whole text, whose
    /// length would count twice.
    fn sections<'s>(
        path: &str,
        source: &'s str,
        check: impl Fn(&str, &[u8]) -> Result<bool, String>,
    ) -> Vec<(&'s str, usize)> {
        let whole = |text: &str| check(path, text.as_bytes()) == Ok(true);
        let mut starts = vec![0];
        for (at, _) in source.match_indices('\n') {
            let (last, cut) = (starts[starts.len() - 1], at + 1);
            if cut < source.len() && whole(&source[last..cut]) && whole(&source[cut..]) {
                starts.push(cut);
            }
        }
        starts.push(source.len());
        (0..starts.len() - 1)
            .map(|part| {
                let end = starts[(part + 2).min(starts.len() - 1)];
                (&source[starts[part]..end], starts[part + 1] - starts[part])
            })
            .collect()
    }

    const FAILURES: usize = 20;

    /// The texts that were read, those that gave the engine's facts, and what differed.
    #[derive(Default)]
    struct Found {
        checked: usize,
        identical: usize,
        failures: Vec<String>,
    }

    /// Changes the first `changed` bytes of a text.
    fn section_agrees(
        path: &str,
        source: &str,
        changed: usize,
        inserts: &[u8],
        check: impl Fn(&str, &[u8]) -> Result<bool, String>,
    ) -> Found {
        let class = |byte: u8| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' => b'a',
            b' ' => b' ',
            _ => 0,
        };
        let bytes = source.as_bytes();
        let mut found = Found::default();
        let mut verify = |input: &[u8]| {
            if found.failures.len() >= FAILURES {
                return;
            }
            found.checked += 1;
            match check(path, input) {
                Ok(same) => found.identical += usize::from(same),
                Err(difference) => {
                    // The line that the mutation changed.
                    let same = input.iter().zip(bytes).take_while(|(a, b)| a == b).count();
                    let from = input[..same]
                        .iter()
                        .rposition(|b| *b == b'\n')
                        .map_or(0, |at| at + 1);
                    let line = input[from..]
                        .split(|b| *b == b'\n')
                        .next()
                        .unwrap_or_default();
                    found.failures.push(format!(
                        "{difference} in {path}: {}",
                        String::from_utf8_lossy(line)
                    ));
                }
            }
        };
        // Borrow each prefix and reuse one buffer for deletion and every insertion at that site.
        let mut mutant = Vec::new();
        let mut at = |position| {
            let (front, back) = bytes.split_at(position);
            verify(front);
            mutant.clear();
            mutant.extend_from_slice(front);
            mutant.extend_from_slice(back.get(1..).unwrap_or_default());
            verify(&mutant);
            mutant.truncate(position);
            mutant.push(0);
            mutant.extend_from_slice(back);
            for &byte in inserts {
                mutant[position] = byte;
                verify(&mutant);
            }
        };
        at(0);
        let mut start = 0;
        for run in bytes[..changed].chunk_by(|a, b| class(*a) != 0 && class(*a) == class(*b)) {
            if run.len() > 2 {
                at(start + run.len() / 2);
            }
            start += run.len();
            at(start);
        }
        found
    }
}

#[cfg(all(test, any(feature = "lang-go", feature = "lang-typescript")))]
#[allow(clippy::expect_used)]
mod tests {
    #[cfg(feature = "lang-go")]
    use super::go;
    use super::support::{first_difference, mutations_agree};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};

    /// The engine side of the oracle, mirroring the dispatch for a Src-role Go file:
    /// grammar pack plus the SQL post-parse, before the shared tails (terms, doc, lines)
    /// that production applies to both paths alike.
    #[cfg(feature = "lang-go")]
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            super::super::lang::lookup_for_source(FileType::Go, path, Some(source))
                .expect("Go pack");
        let post_parse = [super::super::sql::post_parse as engine::PostParse];
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        )
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    #[cfg(feature = "lang-go")]
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) = super::super::lang::lookup_for_source(FileType::Go, path, Some(source))
            .expect("Go pack");
        match go::extract(path, source, false, true, &pack.hooks) {
            None => Ok(false),
            Some(fast) => match first_difference(&fast, &engine_parsed(path, source)) {
                None => Ok(true),
                Some(diff) => Err(format!("{path}: {diff}")),
            },
        }
    }

    #[cfg(feature = "lang-go")]
    const FIXTURES: &[&str] = &[
        "package p\nfunc F() {}\n",
        "package p\nfunc f(l, r Row) {\nrows[[2]int64{l, r}] = true\nif row, ok := rows[[2]Row{l, r}]; ok { use(row) }\n_ = names[[...]string{Limit}]\nload[[]int](l)\nload[[2]Row](r)\nload[[]struct{ a Row }](l)\n}\nvar rows map[[2]int64]bool\ntype Row struct{}\n",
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
        "package p\nimport \"embed\"\n//go:embed a.txt \"b c\"\nvar rows embed.FS\nvar (\n\t//go:embed d\n\tone []byte\n\ttwo string = \"\"\n)\n",
        "package p\nfunc f(x any) { switch y := g(x); y.(type) { case T: h(y) }; switch y := g(x); z := y.(type) { case T: h(z) } }\ntype T struct{}\nfunc g(x any) any { return x }\nfunc h(x any) {}\n",
        "package p\nfunc f(n int) {\n\tswitch n {\n\tcase 1:\n\t\treturn\n\tcase 2:\n\t\tgoto done\n\t}\n\treturn\ndone:\n\tn = 1\n}\n",
        "package p\nvar a = ([]string)(nil)\nvar b = (func(int) T)(nil)\nvar c = (*[4]byte)(d)\nvar e = (chan T)(nil)\nvar g = .5 + (3 * .25)\n",
        "package p\nvar rows = map[*T][]int{{A: 1}: {2}, {3}: nil}\ntype T struct{ A int }\n",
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
        "package p\ntype Base struct{}\ntype Bare struct{ Base }\ntype PtrBare struct{ *Base }\ntype Named struct{ base Base; ptr *Base }\n",
        "package p\ntype Qualified struct{ printer.Buffer }\ntype PtrQualified struct{ *printer.Buffer }\ntype NamedQ struct{ buf printer.Buffer; pbuf *printer.Buffer }\n",
        "package p\ntype Box[T any] struct{ v T }\ntype GB struct{ Box[int] }\ntype PG struct{ *Box[int] }\ntype GQ struct{ printer.Box[string] }\ntype PGQ struct{ *printer.Box[string] }\ntype NG struct{ box Box[int] }\n",
        "package p\ntype Closer interface{ Close() error }\ntype IB interface{ Closer }\ntype IQ interface{ io.Reader }\ntype IG interface{ Box[int] }\ntype Box[T any] struct{ v T }\n",
        "package p\nfunc f() { stmts[i].Pos(); rows[0].Close(); xs[1:2].Run(); m[k].Get(); a.b[j].Name() }\nvar stmts []T\nvar rows []T\nvar xs []T\nvar m map[string]T\nvar i, j, k, key2 int\ntype T struct{}\ntype U struct{ b []T }\nvar a U\n",
        "package p\nfunc f(a, b T, rest ...*T) (out, last *T, err error) { a.F(); b.F(); rest[0].F(); out.F(); last.F(); x, y := a, b; x.F(); y.F(); { x := y; x.F() }; x.F(); return }\n",
        "package p\nfunc f(x any, ch <-chan T) {\nif v, ok := x.(*T); ok { v.F() } else if v := g(); v != nil { v.F() }\nswitch x := x.(type) {\ncase *T: x.F()\ncase nil, U:\n x.F()\ndefault: x.F(); y := x; y.F()\n}\nswitch v := g(); v.K { case 1: w := v; w.F(); case 2: w := g(); w.F() }\nselect {\ncase m, ok := <-ch: m.F(); _ = ok\ncase ch2 <- g():\ndefault: m := g(); m.F()\n}\n}\n",
        "package p\nvar root = &Cmd{Run: func(c *Cmd, args []string) { s := c.Sub(1)[0]; s.F() }}\nfunc f(cb func(c Cmd) error, xs map[string][]T) {\nfor k, v := range xs { k.F(); v[0].F(); for i := range v { i.F() } }\nfor v := range ch { v.F() }\nfor _, v = range xs { v.F() }\nfor i, v := 0, g(); i < 1; i++ { v.F() }\ngo func(c T) (d T) { c.F(); d.F(); return }(c)\nc.F()\nvar a, b T; var c, d = g(), h(1, 2); var e, g2 = pair(); a.F(); b.F(); c.F(); d.F(); e.F(); g2.F()\n}\ntype I interface{ M(c T) (d T) }\ntype F func(c T) T\n",
        "package p\nfunc f() { rows := make([]*T, 3); p := new(T); q := append(rows, p); m := []T{{}}[0]; n := (&T{A: 1}).With(\"a)\", 'b'); z := a + b; rows[0].F(); p.F(); q[1:][0].F(); m.F(); n.F(); z.F(); (*p).F(); Map[int, T](rows).F(); w := func() T { return T{} }; w().F() // it's (\n}\n",
        "package p\nimport (\n\"math\"\ny \"example.com/yaml.v3\"\n)\nconst Limit = 5\nconst Twice = Limit * 2 - math.MaxInt8\nvar table = [...]string{Limit: \"a\", math.MaxInt8: \"b\"}\nvar cfg T\ntype T struct{ Limit, N int; grid [Limit]int }\nfunc f(n int, xs [Limit]T) (last int) {\n_ = T{Limit: n, N: -Limit}\n_ = []T{Limit: {Limit: 1}}\n_ = table[n]\n_ = table[Limit+1:cfg.N]\nif n > Limit && !(cfg.N == y.Max) { cfg.N++; table[0] = \"x\" }\nswitch n { case Limit, y.Min: }\nswitch { case cfg.N < math.\nMaxInt8: }\nfor i := Limit; i < cfg.N; i += Limit {}\nfor range Limit {}\nfor n = range Limit {}\nvar a [Limit + 1]int; _ = a\nvar Limit = Limit; _ = Limit > 1\nselect { case v, ok := <-cfg.ch: _ = v == ok; case cfg.ch <- Twice: }\nLimit:\ngoto Limit\nreturn n << y.Shift\n}\n",
        "package p\nimport \"example.com/at\"\ntype Pair[K, V any] struct{ k K; v V }\ntype List[T any] []T\nfunc Map[T, U any](xs []T, f func(T) U) []U { return nil }\nfunc f(i int, hs []func(int)) any {\nMap[int, string](nil, conv)\nMap[Key](nil, nil)\nNone[*Key]()\nNone[at.Key]()\nat.New[Key, List[int]](Limit)\nhs[i](1)\nhandlers[i](1)\nhandlers[i+1](1)\n_ = Map[int, string]\n_ = grid[row][col] > grid[at.Row][at.Col]\nsorted[offset[lengths[i]]] = i\nfor range grid[row] {}\nif grid[row][i] { }\n_ = (*Pair[Key, int])(nil)\n_ = []List[Key]{{}, List[Key]{}}\nreturn Pair[Key, int]{}\n}\n",
        "package p\ntype Base struct{}\ntype Other struct{}\ntype Both struct {\n\tBase\n\tOther\n\tio.Reader `json:\"r\"`\n\t*Base `json:\"b\"`\n\tn int\n}\ntype rows []struct{ n int }\ntype empty []interface{}\ntype pair [2]Base\ntype cells [N]Base\ntype sized [N * M]Base\ntype param[P *Base,] struct{}\ntype Elt interface{ *Base; Base | Other }\nfunc f() {\n// Doc of the first local.\ntype local struct{ Base }\n// Doc of the second.\ntype second = Base\n}\n",
    ];

    #[cfg(feature = "lang-go")]
    #[test]
    fn go_callbacks_keep_their_own_results() -> std::io::Result<()> {
        let header = "func Render[T any](first, last *T, create func(*T, []byte) (*T, int, int, error), retry func(error) error, options ...*T) (item *T, width, height int, err error)";
        let large = format!("func Large({}) error", ["*Record"; 80].join(", "));
        let source = format!(
            "package p\n{header} {{ return }}\ntype Service interface {{\n Apply(\n fn func(*Record) error, // )\n ) (*Record, error)\n}}\n{large} {{ return nil }}\n"
        );
        let source = source.as_bytes();
        assert_eq!(check("service.go", source), Ok(true));
        let parsed = engine_parsed("service.go", source);
        for (name, expected) in [
            ("Render", header),
            ("Apply", "Apply(fn func(*Record) error) (*Record, error)"),
            ("Large", "…"),
        ] {
            let symbol = parsed
                .facts
                .symbols
                .iter()
                .find(|symbol| symbol.name.as_str() == name)
                .ok_or_else(|| std::io::Error::other(name))?;
            assert_eq!(symbol.signature.as_str(), expected, "{name}");
        }
        let broken = engine_parsed(
            "edit.go",
            b"package p\nfunc Apply(cb func() error { cb() }\n",
        );
        assert_eq!(broken.facts.symbols[0].signature.as_str(), "…");
        Ok(())
    }

    #[cfg(feature = "lang-go")]
    #[test]
    fn differential_oracle_fixtures() {
        let mut diffs = Vec::new();
        let mut bails = Vec::new();
        for (index, source) in FIXTURES.iter().enumerate() {
            match check("fixture.go", source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => bails.push(index),
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
        assert!(
            bails.is_empty(),
            "fixtures the fast path does not read: {bails:?}"
        );
    }

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
    #[test]
    #[ignore = "needs READER_PROBE_ROOT"]
    fn probe_projects() {
        super::support::probe("go", check);
    }

    #[cfg(feature = "lang-go")]
    fn corpus_go_files() -> Vec<std::path::PathBuf> {
        let root = std::env::var_os("GO_PROBE_ROOT").map_or_else(
            || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("research/corpora/sqlc"),
            std::path::PathBuf::from,
        );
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
    #[cfg(feature = "lang-go")]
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
    #[cfg(feature = "lang-go")]
    #[test]
    #[ignore = "full-corpus differential; run with --ignored"]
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
    #[cfg(feature = "lang-go")]
    #[test]
    fn differential_oracle_mutations() -> Result<(), String> {
        let fixtures: Vec<_> = FIXTURES
            .iter()
            .map(|source| ("mutant.go", *source))
            .collect();
        mutations_agree(&fixtures, b"{}", check)
    }

    /// Paired single-thread extraction throughput on the frozen sqlc Go corpus:
    /// fast skim vs tree-sitter engine over the same bytes, best of 3 rounds.
    #[cfg(feature = "lang-go")]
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

    // TypeScript/JavaScript oracle (TASK 227 subtask 3). The skim bails on
    // `.tsx`/`.jsx` (JSX), `.js`/`.cjs` (tree-based CommonJS post-parse) and
    // ambient augmentations; the oracle proves identical-or-bail everywhere.

    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    const TS_FIXTURES: &[(&str, &str)] = &[
        (
            "x.js",
            "module.exports = class Row extends Base { open() { this.shut(); } shut() {} };\n",
        ),
        ("x.js", "module.exports = class { open() {} };\n"),
        (
            "x.js",
            "module.exports = class extends lib.Base {};\nexports.Page = class { a() {} };\n",
        ),
        (
            "x.js",
            "module.exports.Page = class Leaf extends Page { a() {} }\nexports.run = 1\n",
        ),
        (
            "x.js",
            "if (a) { module.exports = class Row {}; }\nfoo.Bar = class {};\n",
        ),
        (
            "x.js",
            "exports = module.exports = class Row { a() {} };\nx = class A {}, y = 2;\n",
        ),
        (
            "x.ts",
            "export const createObject: {\n  <T extends object>(prototype: T): T\n  <T extends object>(prototype: null): Partial<T>\n} = Object.create\ninterface Rows {\n  rows: {\n    <T>(a: T): T\n    <U>(a: U): U\n  }\n}\n",
        ),
        (
            "x.ts",
            "interface A {\n  a: B\n  <T>(b: T): T\n  make: abstract new () => B\n  kind: B['x']\n  <U extends B>(b: U, ...rest: string[]): B\n  (n: number): B;\n  is(b: unknown): b is B\n  <V>(b: V): V\n  get compose(): (rows: this['x']) =>\n    <W extends B>(b: W, n?: number) => Promise<void>\n  set(name: string): void\n  is(type?: string): string | false\n}\ninterface B { x: A }\n",
        ),
        (
            "nested.tsx",
            "const a = `${(\n  <Row a={() => { return { b: `${c({ d })}` } }}>{() => { load({}) }}</Row>\n).toString()} ${{ a }.a}`;\nfunction after() { return a }\n",
        ),
        (
            "x.ts",
            "type Last<T> = T extends [...string[], infer L extends string] ? L : never\ntype Host<T> = T extends [infer A extends Row, infer B extends Row | Page[]] ? [A, B] : T\ntype Bare<T> = T extends infer U extends Row ? U : never\ntype Deep<T> = T extends (infer U extends Row extends Page ? A : B) ? U : never\ntype Part<T> = T extends Box<infer U extends keyof Row> ? Box<U> : { a: Row }\n",
        ),
        (
            "x.ts",
            "interface Get<E> {\n  // First.\n  <K extends keyof E>(key: K): E[K]\n  /** Second. */\n  <K extends string>(key: K): Row // last\n\t<K>(): [K, Row]\n  (key: Row): Row\n}\ntype Use = {\n  <T>(a: T): { b: T }\n  <T = undefined>(b: Row): Row\n}\nclass Row { get: Get<Row>; f(a: { <T>(b: T): T\n  <U>(c: U): Row }): Row { return a(this) } }\n",
        ),
        (
            "elements.tsx",
            "import { Theme, Row, Page as P } from './a';\nconst Ctx = createContext(1);\nexport function View({ rows, on, ...rest }: Props) {\n  const list = rows.map(row => <Row key={row.id} data-id=\"a 'b'\" {...rest} onClick={() => on(row)} />);\n  if (rows.length < 2 && on) { return <></>; }\n  return (\n    <Theme.Provider value={rest}>\n      {/* about */}\n      <P<Item> title='don\"t' icon={<Icon/>} hidden svg:href=\"x&amp;y\">\n        Don't // stop &amp; go `now` &nbsp; {on ? <b>yes</b> : `no ${<i>{rows}</i>}`} {on}\n        {}{...list}\n        <a.b.C /><lower-case>{list.map(function (x) { return <li>{x}</li>; })}</lower-case>\n      </P>\n    </Theme.Provider>\n  );\n}\nconst id = <T,>(value: T) => value;\nconst typed = <T extends Row>(value: T): T => value;\nconst regex = <p>{/a<b/.test(x)}</p>;\nView.defaultProps = { icon: <Icon size={2}/> };\n",
        ),
        (
            "plain.tsx",
            "const Item = styled('li', { keep: (p) => p !== 'open' })<{ open?: boolean; row: RowProps }>(({ theme }) => ({ a: 1 }));\nconst Bar = styled(Item)<BarProps>({ b: rows() < limit });\nconst el = <div className=\"x\">it's</div>;\nfunction later() { return el; }\n",
        ),
        (
            "elements.jsx",
            "const React = require('react');\nmodule.exports = class Box extends React.Component {\n  render() { return <Box.Item a={this.props.a}>{this.state.b}</Box.Item>; }\n};\n",
        ),
        (
            "casts.ts",
            "import { open, Row, Box } from './a';\nconst plain = <Row>open();\nexport function f(input: unknown, small: boolean) {\n  (<Row>input).save(<any>small);\n  const made = <Box<Row>>new Box().fill<Row>(1);\n  const sum = <number>input + 1;\n  const pick = <Row | undefined>open()?.next(1);\n  const none = small ? undefined : input as Row;\n  const other = small ? open() : input as Row;\n  const generic = <T>(value: T): T => value;\n  const typed = <T,>(value: T) => value;\n  use(<{ x: string }>input, <Row[]>[], (<() => void>input)());\n  return <Row>Box.as<Row>(input).last(none, other);\n}\n",
        ),
        (
            "non_null_operands.ts",
            "import { Part, open } from './a';\nexport function f(a?: Part, b?: Part, w?: Part[]) {\n  if (a && !b!.ready() && !w!.at(-1)!.close(a!.size)) { a!.go(); }\n  const both = a && b!.make();\n  const sum = a!.size + b!.size;\n  delete a!.rows[b!.key];\n  run(a!.x - b!.y, !a!.z);\n  return typeof a!.run() === 'x' || open()!.rest!.next();\n}\n",
        ),
        (
            "sole_members.ts",
            "// Registers the clean-up.\nadd({ dispose() { stop(); } });\n// Keeps one.\nconst one = { run() {} };\n// Not of the member.\nexport const make = () => ({ close() {} });\ncall(1,\n  // Of the brace.\n  { schedule: () => stop() });\n// A part of both.\ntype Both = Base & { publish(): void };\n// Above.\nexport function lone(): Base & { flush(): void } { return open(); }\ninterface Holder { /** Of the field. */ deep: { /* inside */ a: string; }; b: { c: number /* behind */ } }\n",
        ),
        (
            "module_types.ts",
            "type Module = typeof import('node:module') & { x: 1 };\nlet loaded: typeof import('./page') | undefined;\nexport type Action = import('./actions').Changed;\nexport function f(this: import('mocha').Context, a: Pick<import('./types').Row, 'id'>) {}\nconst page = await load<typeof import('./other')>();\n",
        ),
        (
            "small_forms.ts",
            "import { arch, type } from 'os';\nexport interface Problems<T> { get key(): Row; set key(row: Row); get: string; set(a: T): void; readonly a: number }\nclass Shell { env: typeof process.env = process.env; #all: Promise<typeof process.env>; }\ntype();\n",
        ),
        (
            "trailing_comments.ts",
            "export const first = 1; // about first\nexport const second = 2; // about second\n// Above third.\nexport const third = 3;\n/** Kept. */\n@Marked() // not this\nexport class Fourth {\n  a: string; // about a\n  b(): void {} /* about b */\n  c(): void {}\n  d(): unknown /* about d */;\n  e(): void {}\n}\nenum Kind { One, // about one\n  Two }\n",
        ),
        (
            "members.ts",
            "enum Color { Red = 'r', Green, 'quoted' = 3 }\nclass Limits {\n  /** Top. */\n  static readonly MAX: number = 5;\n  private static low = 1;\n  static #secret = 3;\n  static make = () => 1;\n  declare static x: number;\n  plain = 4;\n}\nfunction f(c: Color) { return c === Color.Red && Limits.MAX > low; }\n",
        ),
        (
            "annotated.ts",
            "function f() {\n  const stream: ReadableStream | undefined = open();\n  const key: unique symbol = Symbol();\n  return [stream, key];\n}\n",
        ),
        (
            "members.js",
            "class Limits {\n  static low = 1;\n  static make = () => 1;\n  plain = 4;\n}\nconst f = () => Limits.low;\n",
        ),
        (
            "annotated_functions.ts",
            "import type { Context, Handler, Generic, Lib } from './a';\nexport const alias: Handler = (c) => { c.header() };\nexport const generic: Generic<string> = async (c, t) => { c.header() };\nexport const inline: (c: Context, n?: Map<string, number>) => void = (x, y) => { x.header() };\nexport const either: (c: Context) => void = alias ? (x) => { x.header() } : function (y) { y.status() };\nexport const poly: <T>(c: T) => void = (c) => c.header();\nexport const nested: Lib.Handler = (c) => c.header();\nexport const made: Handler = make((c) => c.header());\nexport const gen: Handler = function* (c) { c.header() };\nexport const plain: Handler = function (c) { c.header() };\nexport const wrapped: ((c: Context) => void) = (c) => c.header();\nexport class Box { run: Handler = (c) => { c.header() }; go: (c: Context) => void = (x) => { x.status() }; pick: Handler = a ? (c) => c.b() : d }\nfunction local() { let f: Handler = c => c.header(); f = c => c.status(); for (const g: Handler = (c) => c.x();;) {} }\n",
        ),
        (
            "type_level_parameters.ts",
            "function fail(m: string): boolean { return true }\nexport function run(cb: (fail: string, { a, b: c }?: X) => void, k: { on(fail: number): void; (fail: A): B; new (fail: C): D }): void {\n  fail('a');\n  const f = cb as (fail: (deep: Error) => void) => new (fail: D) => E;\n  type G = { on(fail: number): void };\n}\ninterface Q { on(fail: number): Q; (fail: A): B }\ndeclare function amb(fail: string): void;\nexport const v = (cb: (fail: Error) => void) => fail('c');\n",
        ),
        (
            "awaited_type_arguments.ts",
            "import { api, load } from './api';\nexport class Client {\n  async get<T>(path: string): Promise<T> { return null as T }\n  #raw<T>(): T { return null as T }\n  async run(other: Client) {\n    const user = await this.get<User>('/u');\n    let page = await api.pages.first<Page>();\n    page = await other.get<Page>('/p', 1);\n    if (!other.get<Page>('/q') || !api.ready<A>()) return await load<Page>();\n    const both = user ?? (await api.get<B>(1, 2));\n    const sum = page + api.count<number>();\n    await this.#raw<string>();\n    return typeof load<D>('x');\n  }\n}\n",
        ),
        (
            "client.mjs",
            "export default { send, deliver: /* local */ send };",
        ),
        (
            "callback.ts",
            "function make(): Handler { return function work(c, next/** meta */) { c.send() } }",
        ),
        (
            "options.js",
            "import flag from './flag'; const defaults = { handlers: [function run() { const flag = get(); return flag && flag.enabled; }] };",
        ),
        ("spread.js", "export default { deliver: send, ...other };"),
        (
            "literals.js",
            "export default { flag: true, reset: false, key: null };",
        ),
        (
            "order.js",
            "export default { deliver: old, ...other, deliver: send, flag: true };",
        ),
        (
            "masked.js",
            "import client from './client.mjs'; function shadow(client) { client.deliver() }",
        ),
        (
            "alias.ts",
            "type A<Env = {}, P extends string = string> = [Env, P, other.Env]; type B = Env;",
        ),
        (
            "callback.ts",
            "listen(/* metadata */ (value) => value.name);",
        ),
        (
            "callback.js",
            "listen('ready', /* contextual argument */ (event) => event.send());",
        ),
        (
            "cast.ts",
            "const f = () => source as Service; const v = source as Service;",
        ),
        (
            "cast.ts",
            "async function f() { const v = await send() as Service; }",
        ),
        (
            "context.ts",
            "type Handler = (arg: Box) => void; function make(): Handler { return (box) => box.send() }",
        ),
        (
            "x.ts",
            "import def, { a, b as c, type T } from \"mod\";\nimport * as ns from \"ns\";\nimport \"side\";\nimport type { U } from \"types\";\nconst v = def(a, c, ns);\n",
        ),
        (
            "x.ts",
            "export const x = 1;\nexport function f(p: number): string { return \"\"; }\nexport class C extends B implements I { m() { return x; } }\nexport interface I { m(): number }\nexport type A = string | number;\nexport enum E { A, B }\n",
        ),
        (
            "x.ts",
            "export { f as g, C } from \"mod\";\nexport * from \"all\";\nexport * as ns from \"ns2\";\nimport { h } from \"./h\";\nexport { h };\n",
        ),
        (
            "x.ts",
            "const { a, b: renamed = 2, ...rest } = obj;\nlet [x, , y = 3] = arr;\nvar z: string = \"s\";\nfunction f({ p, q }: Opts, [r]: Pair) { return p; }\n",
        ),
        (
            "x.ts",
            "const add = (a: number, b: number) => a + b;\nconst named = function inner(this: void, x: any) { return x; };\nasync function* gen() { yield await fetchIt(); }\nfunction over(x: string): string;\nfunction over(x: number): number;\nfunction over(x: unknown) { return x; }\n",
        ),
        (
            "x.ts",
            "class C extends Base implements Shape {\n  static count = 0;\n  #secret = 1;\n  private name: string;\n  get label() { return this.name; }\n  set label(v: string) { this.name = v; }\n  async load() { return this.#secret; }\n  static create() { return new C(); }\n}\n",
        ),
        (
            "x.ts",
            "interface I extends J {\n  x: number;\n  y?: string;\n  m(a: number): boolean;\n  [k: string]: unknown;\n}\ntype T = { a: number } & { b: string };\ndeclare module \"ambient\" { export const q: number; }\n",
        ),
        (
            "x.ts",
            "import { Base } from \"./base\";\n/** Adds a column. */\ndeclare module \"./base\" {\n  // More of it.\n  interface Row extends Base<string> { id: number; name?: string; run(a: number): void }\n  interface Table { rows: Row[] }\n}\nexport const limit = 3;\n",
        ),
        (
            "x.ts",
            "export {};\ndeclare global {\n  interface Window { shop: Shop; open(): void }\n  /** Names. */\n  export interface Shop { id: string }\n  namespace Express { interface Request { user: User } }\n}\ndeclare module \"*.svg\" {\n  import type { Icon } from \"./icon\";\n  const icon: Icon;\n  export default icon;\n}\n",
        ),
        (
            "x.ts",
            "declare module \"shop\" {\n  import { Row } from \"./row\";\n  export * from \"./all\";\n  export { Row };\n  export type Key = string | number;\n  export function load(key: Key): Row;\n  export class Store { get(key: Key): Row; private rows: Row[] }\n  enum Kind { A, B }\n  namespace inner { const depth: number }\n}\ndeclare module \"bare\";\ndeclare global { var shop: Row; function open(row: Row): void }\n",
        ),
        (
            "x.d.ts",
            "/// <reference path=\"./other.d.ts\" />\ndeclare global { interface Window { shop: number } }\ndeclare module \"./row\" { interface Row { id: number } }\nexport {};\n",
        ),
        (
            "x.ts",
            "const a = obj.method(arg).prop?.deep;\nconst b = obj[key];\nconst c = new Thing(arg);\nconst d = obj?.fn?.(x);\nconst e = ns.CONST;\nconst f = a ?? b || c && d;\nconst g = `t ${a + b} u`;\nconst re = /ab[/c]+/gi;\n",
        ),
        (
            "x.ts",
            "function f(xs: number[]) {\n  let s = 0;\n  for (const x of xs) { s += x; }\n  for (let i = 0; i < 3; i++) { s += i; }\n  for (const k in obj) { s += 1; }\n  while (s < 9) { s++; }\n  do { s--; } while (s > 0);\n  if (s > 1) { s = 1; } else if (s > 2) { s = 2; } else { s = 3; }\n  switch (s) { case 1: s = 10; break; default: s = 0; }\n  try { mayThrow(); } catch (e) { s = -1; } finally { s += 0; }\n  return s;\n}\n",
        ),
        (
            "x.ts",
            "const v = process.env.NODE_ENV;\nprocess.env.X = \"1\";\nconst y = process.env[\"DYN\"];\nfunction g() { const process = fake; return process.env.Y; }\n",
        ),
        (
            "x.test.ts",
            "import { describe, it, beforeEach } from \"vitest\";\ndescribe(\"suite\", () => {\n  beforeEach(() => { process.env.MODE = \"t\"; });\n  it(\"works\", () => { expect(1).toBe(1); });\n  test.each([[1]])(\"each %s\", (n) => { check(n); });\n});\n",
        ),
        (
            "x.ts",
            "const req = require(\"mod\");\nconst part = require(\"other\").thing;\nconst { destructured } = require(\"third\");\nmodule.exports = function named() { return 1; };\nexports.extra = 2;\n",
        ),
        (
            "x.ts",
            "const impl: Iface = {\n  method() { return 1; },\n  arrow: () => 2,\n  value: 3,\n};\nconst plain = { fn() { return 0; } };\n",
        ),
        (
            "x.ts",
            "namespace NS {\n  export const v = 1;\n  export function f() { return v; }\n  export interface Inner { x: number }\n}\nconst w = NS.f();\n",
        ),
        (
            "x.ts",
            "enum E { A = 1, B = \"s\", C }\nconst e1 = E.A;\nconst r = f<E>(x) as C;\nconst n = maybe!;\ntype G<T extends object = {}> = T;\nconst made = id<number>(42);\nfunction id<T>(v: T): T { return v; }\n",
        ),
        (
            "x.ts",
            "export const sql = \"SELECT * FROM t WHERE id = $1\";\nconst q = conn.query(`SELECT ${col} FROM t`);\n",
        ),
        (
            "x.ts",
            "const a = x satisfies Shape;\nconst b = y as unknown as string;\nconst c = z!.prop;\nlet t: number | undefined;\n",
        ),
        (
            "x.d.ts",
            "declare function ambientFn(x: number): string;\ndeclare const ambientConst: number;\n/** Doc. */\ndeclare let one: A, two: B<C>;\ndeclare var host: { run(): void };\nexport declare const api: Api;\nexport declare var older: Api | null;\ndeclare namespace Space { const inner: A }\nfunction f() { declare const none: A }\ninterface Declared { m(): void }\ndeclare class DeclClass { constructor(); method(): void }\n",
        ),
        (
            "x.tsx",
            "export const el = <div className=\"x\">{value}</div>;\n",
        ),
        (
            "x.ts",
            "abstract class A { abstract run(): void; }\nclass B extends A { run() {} }\nconst inst = new B();\nconst ok: A = inst;\n",
        ),
        (
            "x.ts",
            "@Component({ selector: \"app\" })\nclass App {\n  @Input() title: string;\n  @Log()\n  render() { return this.title; }\n}\n",
        ),
        (
            "x.mjs",
            "import { readFile } from \"node:fs\";\nexport async function load(path) { return readFile(path, \"utf8\"); }\nconst direct = load;\n",
        ),
        (
            "x.ts",
            "function outer() {\n  const shadow = 1;\n  function inner() { return shadow; }\n  const arrow = () => shadow;\n  if (true) { const blockLocal = 2; arrow(); }\n  return inner;\n}\ntry { may(); } catch (err) { log(err); }\n",
        ),
        (
            "x.ts",
            "label: for (;;) { break label; }\nfunction f() { return; }\nconst o = { a: 1, \"sp ace\": 2, [computed]: 3, get g() { return 1; }, async h() {} };\n",
        ),
        (
            "x.ts",
            "function a(x) {\n  if (x instanceof T) { x.a() } else x.b();\n  if (y && x instanceof T && z == 1 && x.c()) x.d();\n  if (y || x instanceof T) x.e();\n  if ((x instanceof T || y) && z) x.f();\n  if ((x instanceof T && y) || z) x.g();\n  while (x instanceof T) { x.h(); x = x.next() }\n  return x instanceof T ? x.i() : x.j()\n}\n",
        ),
        (
            "x.js",
            "function a(x) {\n  if (x instanceof T) { x.a() } else x.b();\n  if (y && x instanceof T && z == 1 && x.c()) x.d();\n  if (y || x instanceof T) x.e();\n  if ((x instanceof T || y) && z) x.f();\n  if ((x instanceof T && y) || z) x.g();\n  while (x instanceof T) { x.h(); x = x.next() }\n  return x instanceof T ? x.i() : x.j()\n}\n",
        ),
        (
            "x.ts",
            "function a(x, y) {\n  if (!(x instanceof T)) return;\n  x.a();\n  if (!(y instanceof T) || z) { throw e; }\n  y.b();\n  if (!(z instanceof T) && y) return\n  z.c();\n  if (!(q instanceof T)) { q.d(); return } else q.e();\n  for (;;) { if (!(x instanceof U)) { log(x); continue /* c */ } x.f() }\n  if (!(x instanceof V)) { return;; }\n  x.g()\n}\nif (!(w instanceof T)) throw w // c\nw.h();\n",
        ),
        (
            "x.js",
            "function a(x, y) {\n  if (!(x instanceof T)) return;\n  x.a();\n  if (!(y instanceof T) || z) { throw e; }\n  y.b();\n  if (!(z instanceof T) && y) return\n  z.c();\n  if (!(q instanceof T)) { q.d(); return } else q.e();\n  for (;;) { if (!(x instanceof U)) { log(x); continue /* c */ } x.f() }\n  if (!(x instanceof V)) { return;; }\n  x.g()\n}\nif (!(w instanceof T)) throw w // c\nw.h();\n",
        ),
        (
            "x.ts",
            "const f = (x) => g(x instanceof T && x.a()) && x.b();\nif ((a, x instanceof T)) x.c();\nif (x instanceof T == y) x.d();\nif (-x instanceof T) x.e();\nif (a + x instanceof T) x.f();\nif (x.y instanceof T) x.g();\nif (x instanceof n.T) x.h();\nif (((x instanceof T))) x.i();\nif (!!(x instanceof T)) x.j();\nif (v = x instanceof T) x.k();\nif (xs.some((x) => x instanceof T)) x.l();\nif (x instanceof T ? a : b) x.m();\nif (!(x instanceof T && y)) { } else { x.n() }\nif ((x instanceof T).y) x.o();\nif (x instanceof T ?? y) x.p();\nif (a && (b || (x instanceof T && c))) x.q();\nif (a && (b && (x instanceof T)) && x.r()) x.s();\nlabel: if (!(x instanceof T)) break label;\nx.t();\nswitch (a) { case 1: if (!(x instanceof T)) break; x.u() }\n",
        ),
        (
            "x.js",
            "const f = (x) => g(x instanceof T && x.a()) && x.b();\nif ((a, x instanceof T)) x.c();\nif (x instanceof T == y) x.d();\nif (-x instanceof T) x.e();\nif (a + x instanceof T) x.f();\nif (x.y instanceof T) x.g();\nif (x instanceof n.T) x.h();\nif (((x instanceof T))) x.i();\nif (!!(x instanceof T)) x.j();\nif (v = x instanceof T) x.k();\nif (xs.some((x) => x instanceof T)) x.l();\nif (x instanceof T ? a : b) x.m();\nif (!(x instanceof T && y)) { } else { x.n() }\nif ((x instanceof T).y) x.o();\nif (x instanceof T ?? y) x.p();\nif (a && (b || (x instanceof T && c))) x.q();\nif (a && (b && (x instanceof T)) && x.r()) x.s();\nlabel: if (!(x instanceof T)) break label;\nx.t();\nswitch (a) { case 1: if (!(x instanceof T)) break; x.u() }\n",
        ),
        (
            "x.ts",
            "export const A = class extends Base<T> implements P, Q<T> {\n  /** doc */\n  run() { this.add(); }\n  static x = 1;\n};\nconst B = class Named {}, C = 1;\nfunction f() { const D = class extends n.Base { go() {} }; new D().go(); var E = class {}; }\nlet F: typeof A = class extends A {};\nG = class extends A { no() {} };\nexport default class extends A {}\nconst H = (class extends A {});\n",
        ),
        (
            "x.js",
            "export const A = class extends Base {\n  run() { this.add(); }\n};\nconst B = class Named {}, C = 1;\nfunction f() { const D = class extends n.Base { go() {} }; new D().go(); var E = class extends D {}; }\nG = class extends A { no() {} };\nconst H = (class extends A {});\nmodule.exports = class extends A {};\n",
        ),
        (
            "x.ts",
            "const load = () => import(\"./page\");\nconst later = async () => import('./later'), other = 1;\nfunction open() { return import(\"./open\") }\nasync function f() {\n  const { render, stop: halt } = await load();\n  const page = await later();\n  let { Door } = await open();\n  render(); halt(); page.run(); new Door().go();\n}\nasync function g(load) { const { no } = await load(); no() }\n",
        ),
        (
            "x.js",
            "const load = () => import(\"./page\");\nasync function f() { const { render } = await load(); render(); const all = await load(); all.x() }\n",
        ),
        (
            "x.ts",
            "interface Stores<T> { [name: string]: T }\ninterface Fixed { readonly [name: string]: Store; }\ninterface Both { [name: string]: Store; size: number }\nmapValue(this.getStores(), (store, key) => store.open());\nmapValue(stores.all, /* c */ function (store) { store.open() });\nmapValue({ a }, (store) => store.open());\nmapValue(...stores, (store) => store.open());\neach(stores[0], (store) => store.open());\n",
        ),
        (
            "x.ts",
            "function a(x: U, e: Ev) {\n  if (isDisk(x)) x.a(); else x.b();\n  if (!isDisk(x)) return;\n  x.c();\n  assertDisk(x.y); x.y.d();\n  if (e.kind === \"open\" || e.kind === \"half\") e.e(); else e.f();\n  if (e.kind !== 'open' && e.ok) { e.g() } else { e.h() }\n  switch (e.kind) { case \"open\": e.i(); case Kind.Shut: e.j(); break; case x: e.k(); return; default: e.l() }\n  return x instanceof A || isB(x) ? x.m() : x.n();\n}\nlet late; if (q) late = new Disk(); else late = pick(); late.o();\nlet gone = null; gone = await pick(); gone.p();\nfor (let i; ; i = i.next()) i.q();\n",
        ),
        (
            "x.ts",
            "class A {\n  \"~find\"(e: E): R { return this[\"~find\"](e) }\n  'x-y'(): void {}\n  static async \"go\"() {}\n  \"a b\"(): R {}\n  \"a\\\"b\"() {}\n  \"\"() {}\n  \"field\": T = 1;\n  7() {}\n}\ninterface I { \"~find\"(e: E): R; 'n'?(): S; \"p q\"(): S; \"v\": T }\nabstract class B { abstract \"~x\"(): T }\n",
        ),
        (
            "x.ts",
            "const o = { \"m-n\"(): T { }, \"k\": () => 1 };\nsuper_[\"~x\"]();\na.b[\"c\"](1, 2);\na?.[\"c\"]();\na[\"c d\"]();\na[\"c\" + d]();\na[`c`]();\na[\"c\"].d();\nit[\"each\"]([1])(\"t\", () => {});\napp[\"get\"](\"/\", (c) => c.x());\nf()[\"g\"]();\n(a[\"c\"])();\na[\"c\"]`t`;\n",
        ),
        (
            "x.js",
            "class A {\n  \"~find\"(e) { return this[\"~find\"](e) }\n  'x-y'() {}\n  \"a b\"() {}\n}\nconst o = { \"m-n\"() { }, \"k\": () => 1 };\na.b[\"c\"](1, 2);\na[\"c\"].d();\nnew a[\"C\"]();\nit[\"each\"]([1])(\"t\", () => {});\napp[\"get\"](\"/\", (c) => c.x());\nrequire(\"x\")[\"y\"]();\n",
        ),
        (
            "x.ts",
            "const x = a > b ? a : b;\nx ??= fallback;\nx ||= other;\ncount++;\n--count;\ndelete obj.prop;\nvoid call();\nconst t = typeof x;\nconst inst = y instanceof Thing;\nconst inn = \"k\" in obj;\n",
        ),
        (
            "x.ts",
            "export default class {\n  start() {}\n}\nexport default function def() {}\nconst anon = function () {};\n",
        ),
        (
            "x.ts",
            "interface Empty {}\ninterface WithIndex { [key: string]: number }\ninterface Overloaded { f(): void; f(x: number): void; }\n",
        ),
        (
            "x.ts",
            "let a = 1, b = \"two\";\nconst f = (x = 5, ...rest: number[]) => rest;\nfunction g<T = string>(...args: T[]) { return args; }\n",
        ),
        (
            "x.ts",
            "class Counter {\n  increment = () => { this.n++; };\n  n = 0;\n}\nconst c = new Counter();\nc.increment();\n",
        ),
        (
            "x.ts",
            "const nested = { deep: { value: compute() } };\nconst call = factory().create().build();\nconst chain = a.b.c.d.e;\n",
        ),
        (
            "x.ts",
            "type Fn = (a: number) => string;\ntype Tup = [string, number, ...boolean[]];\nconst fn: Fn = (a) => \"\";\n",
        ),
        (
            "x.ts",
            "export const reExported = value;\nexport { reExported as renamed };\n",
        ),
        (
            "x.ts",
            "async function run() {\n  for await (const chunk of stream) { sink(chunk); }\n  return await Promise.all(jobs);\n}\n",
        ),
        (
            "x.ts",
            "const sym = obj[Symbol.iterator]();\nconst tagged = tag`raw ${value}`;\nconst big = 12345678901234567890n;\n",
        ),
        (
            "x.ts",
            "#!/usr/bin/env node\n// doc\nimport a from \"b\";\na();\n",
        ),
        ("x.ts", "const a = `x\\u{15B}y ${b} \\n`;\n"),
        ("x.ts", "let p;\nfor (p in t[s]) { f(p); }\n"),
        (
            "x.ts",
            "export declare namespace S { export { type A as A, type B as B, }; }\n",
        ),
        ("x.ts", "g(\"/a\", Page<T>, { b });\nconst x = Page<T>;\n"),
        (
            "x.ts",
            "async function f() { let m: A; { m = await k.l<T>(x); } }\n",
        ),
        (
            "x.ts",
            "function f(cb: A | z.B) { const k = [cb]; return k; }\ninterface I { u: A.B | C; v: D | E }\n",
        ),
        (
            "x.mjs",
            "const a = 1;\nexport { a, default as b } from \"a\";\np.one = function (x, y) { return x; };\nclass K { f = 1; // c\n  m() {} }\n",
        ),
        ("x.ts", "export { a as any, b as null, c as void };\n"),
        (
            "x.ts",
            "const a = [[1, 2], x < y, i<n];\nfor (let i = 0; i<n; i++) { f(i); }\n",
        ),
        (
            "x.ts",
            "/** d */\n@C({ s: \"app\" })\nexport class App {\n  @Input() title: string;\n}\n@C()\nexport default class Two {}\n// e\n@A @B(x)\nabstract class Three {}\n",
        ),
        (
            "x.ts",
            "const a: H = { run() {}, ...patch };\nconst b: H = { ...patch, run() {} };\nconst c: H = { run: () => 1, [key]: 2, stop() {} };\nconst d: H = { run() {}, [key]() {} };\nconst e: H = { run: () => 1, x: { ...patch } };\n",
        ),
        (
            "x.js",
            "function a() {\n  let q = f();\n} // tail\nclass B {} // b\nconst c = () => { q(); } /* d */ // e\nlet d = 1 /* Tab */\nconst e = () => {}\n//# sourceMappingURL=x.js.map",
        ),
        (
            "x.mjs",
            "export function a() { let q = f(); } // a\nexport class B {} // b\nexport default function c() { let q = f(); } // c\n/* d */ const e = () => {};\n",
        ),
        (
            "x.js",
            "if (a) { let q = f(); } // c\nfor (;;) {} // d\ntry { let r = f(); } catch { let s = f(); } // e\nvar t // f\n= 1;\nreturn_: while (a) { break } // g\n",
        ),
        (
            "x.js",
            "var u // c\n/* d */ function v() {}\nvar w = f() // c\n(x)\nvar y = 1 // c\n++z\n",
        ),
        (
            "x.js",
            "class K { a = () => { q } // c\n  b() {}\n  c() { let r = f() } // d\n}\n",
        ),
        (
            "x.js",
            "exports.a = function () {}, exports.b = () => 1;\nexports.c = 1, exports.d = class {};\ng(), module.exports = function h() {};\n",
        ),
        ("x.js", "module.exports = { a() {} }, b();\n"),
        (
            "x.mjs",
            "export const { a, b: c, d = 1, ...e } = f;\nexport let { g } = h;\nexport var i = function () {}, j = () => 1;\n",
        ),
        (
            "x.mjs",
            "let process;\nprocess = (await import(\"node:process\")).default;\nprocess.env.HOME;\n",
        ),
        ("x.mjs", "function process() {}\nprocess.env.HOME;\n"),
        (
            "x.mjs",
            "const a = f(import.meta, b.c);\ng(import.meta.url);\n",
        ),
        (
            "x.js",
            "var as = function (a) { return a.b };\nas.prototype.c = function () {};\nfunction g(href, as) { return as(href) }\nconst { as: x } = y;\n",
        ),
        (
            "x.js",
            "(function (window, undefined) { var undefined; return undefined })(this);\ntry { a } catch (undefined) { b }\n",
        ),
        ("x.js", "const t = `${e}\\0${f}`;\ntag`\\0${a}\\012b\\7`;\n"),
        (
            "x.mjs",
            "async function h() {\n  const r = await (a(b) ? c : d(e)).json();\n  await (x)[0]; await (x)`z`; await (x)?.y; !await (x).y;\n  return await (this.l[r] = load(r));\n}\n",
        ),
        (
            "x.mjs",
            "async function h() { f(await (c)); (await (c)(d)).e; g(a, await (c)) }\n",
        ),
        (
            "x.js",
            "const a = new b[c](d);\nconst e = new f[g];\nnew this.p[process.env.X](r);\n",
        ),
        (
            "x.mjs",
            "export { _a as undefined, _b as enum, _c as yield };\n",
        ),
        (
            "x.js",
            "for (const i of r) /^ *\"$/.test(i) ? a : b;\nif (f(x)) /a'b/.test(y);\na.if(x) / y / z;\n",
        ),
        (
            "x.js",
            "const x = { get, set\n};\nfor (const { types, set\n} of y) f(set\n);\n",
        ),
        ("x.js", "\u{feff}var TL = { a: 1 };\n"),
        ("x.js", "\u{feff}/* doc */\nfunction f() {}\n"),
        ("x.mjs", "await (0, a.b)(c);\n"),
        (
            "x.js",
            "module.\nexports.fetch = function fetch() {};\nmodule /* c */.exports.b = () => 1;\nA.\nprototype.c = function () {};\n",
        ),
        (
            "x.ts",
            "mock(\"a\", async (load) => {\n  const all = await load<typeof import(\"./a\")>();\n  return all;\n});\nf<typeof import('x')>(y);\nconst app = new App();\napp.run();\n",
        ),
        (
            "x.ts",
            "export async function load() {\n  const { run, stop: halt, ...rest } = await import(\"./a\");\n  const all = await import('./b');\n  let run2 = await import(name);\n  run(); halt(); all.go(); rest.x();\n  return import(\"./c\");\n}\n",
        ),
        (
            "x.ts",
            "type H<E> = (c: Ctx<E>, next: () => void, o?: { a: (x: A) => B }) => R;\ntype Q = (a: 'x', b: B) => R;\ntype O = ((c: C) => R) | null;\nexport type P = <T>(c: C) => R;\nconst a = (o: O): H<E> => async function a(c, next) { return c.x(); };\nconst b = (o: O): H => (c, next) => c.x();\nfunction d(): (e: E) => void { return (e) => e.x(); }\nconst e = function (): H { return function (c) { c.x(); }; };\nclass K { m(): H<E> { return (c) => c.x(); } get g(): H { return (c) => c.x(); } }\nfunction f(): H { if (a) { return (c) => c.x(); } const g = (c) => c.x(); return g; }\nconst h = (): a.H => (c) => c.x();\nconst i = (): ((c: C) => R) => (c) => c.x();\nconst j = (): H => ((c) => c.x());\nfunction* k(): H { return (c) => c.x(); }\nconst l = (): H => (): H => (c) => c.x();\n",
        ),
        (
            "x.ts",
            "export const wide = <\n  Input,\n  // the \"path\"\n  P extends { in: { a: 'x>' } } = { in: { a: 'x>' } },\n  /* c */ F extends (v: Input) => any = (v: Input) => any,\n>(\n  target: Input, /* t */\n  run: F, late?: Array<{ a: number }>\n): Pool<Input, P, F> => {\n  return pool;\n};\nconst short = <V extends { a: B }>(o: V, c: C) => c.go(o, {\n  a: 1\n});\nclass Box<T extends { a: string } = { a: string }> extends Base<T> { hold = async <V extends { b: B }>(\n  v: V\n) => { v; }; wait = 1; }\nconst named = async function named<T>(\n  a: { b: T }\n) { return a; };\nconst url = \"http://a/*b\";\n",
        ),
        (
            "x.js",
            "exports.run = function (\n  { a },\n  b // last\n) { return b; };\nA.prototype.go = (a, {b}) => a;\nmodule.exports = function make({ a }, b) {};\nconst f = ({ a } = {}) => a;\nclass K { m = ({ a }) => a; n({ a }, /* x */ b) {} }\n",
        ),
        (
            "x.ts",
            "interface Route<T, E extends { a: B } = { a: B }> { <R>(p: string, h?: H<R>): T; (p: B): T; new (q: C): D }\ninterface Mixed { (a: A): B; (a: B): C; go(): D }\ninterface Bare { (a: A); }\ninterface Same { (a: A): Promise<B>; (b: B): B; repo: Repo<User>; 'x': Repo<User, ns.B>; deep: Repo<Box<User>>; lit: Repo<'a'>; map?: Map<string, User>; list: Array<User> }\nclass App { get: Route<this>; put!: Route<this, B>; private box: Box< User >; all: ns.Route<this>; constructor(private repo: Repo<User>) {} }\n",
        ),
        (
            "x.ts",
            "export type Node =\n  | A // first\n  | ns.B<T>\n  | null;\ntype Lit = 'a' | B;\ntype Both = (A & B) | C;\nfunction f() { type Inner = A | B; }\nclass K { a: A | null = null; b?: A | B; c: null | undefined | A<B>; d: A & B; e: A[] | null; f: (() => A) | null; g: { a: A }; h: 'x' | A; i: typeof x; j: A['b']; k: | A | B | C; constructor(private m: A | undefined, readonly n?: A | B) {} }\nclass L { l /* c */ : /* d */ A /* e */; }\ninterface I { a: A | null; b?: A | B; c: () => A; d: A[]; e: { a: A }; 'f': [A, B]; g: A extends B ? C : D; h: keyof A; readonly i: A }\n",
        ),
        (
            "x.ts",
            "class K { #p: any; m(a, ns) { if (this.a instanceof A) { this.a.x(); } if (a.b.c instanceof A && a.b.c.d()) { a.b = 1; a.b.c.x(); } if (this.#p instanceof A) { this.#p.x(); } if (a?.b instanceof A) { a.b.x(); } if (a.b! instanceof A) { a.b.x(); } if (a[0] instanceof A) { a[0].x(); } if (a().b instanceof A) { a().b.x(); } if (a.b instanceof ns.A) { a.b.x(); } if (a . b instanceof A) { a.b.x(); } if (this instanceof A) { this.x(); } if (!(a.b instanceof A)) return; a.b.x(); } }\n",
        ),
        (
            "x.ts",
            "const make = ({ a }: { a?: number } = {}): Pool => pool;\nexport const held = function (): Pool { return pool; };\nabstract class A { hold = (): Pool => pool; abstract cut(): Pool; \"odd\"(): Pool { return pool; } }\ninterface I { chain(): this; \"x\"(): Pool }\ndeclare function far(): Pool;\nfunction outer() { const inner = (): Pool => pool; return inner; }\n",
        ),
        (
            "x.ts",
            "let router: Router<string>;\nrouter = make();\nrouter.add(1);\nlet some: A | B;\nsome = make();\nsome.go();\nlet any: any;\nany = new C();\nany.go();\n",
        ),
        (
            "x.ts",
            "export class Hall {\n  rows: Row[] = []; #held?: readonly Row[]; byName = new Map<string, Row>(); shelf: Map<string, Row[]> = new Map(); named: Rows = new Map(); base: Row = new Low();\n  index: { [name: string]: Row } = {}; pair: [string, Row | null] = null; calls: (() => Row)[] = []; both: Array<Row> | Set<Row>;\n  constructor(private readonly kept: Set<Row>, all: ReadonlyArray<Row>) {}\n  list(): Row[] { return this.rows }\n  async later(): Promise<Map<string, Row>> { return this.byName }\n}\n",
        ),
        (
            "x.ts",
            "function loops(all: Map<string, Row>, x: unknown) {\n  for (const [name, row] of all) row.go()\n  for (const { key, held: other, ...rest } of this.rows) { other.go() }\n  for (const row of all.values()) { row.go() }\n  for (let row of [...all.keys()]) row.go(); for (const a of b) a.go()\n  for await (const [[deep], b = 1, , last] of open()) last.go()\n  const first = this.rows[0]; const [left, , right] = first.pair(); const held = this.held!\n  const values = Object.values(all), more = 1; const { a } = b; const list = Array.from(all.keys())\n  const local = new Map<string, Row>(); const typed: Map<string, Row> = new Map(); const named: Rows = new Map(); const less: Row[] = open(); const bare = new Set()\n  const cast = x as Row; const some = this.rows[first.at]?.kids; let row = this.rows[1]\n  if (a) for (const [k] of all) k.go()\n  else for (const [k] of all) { k.go() } \n}\n",
        ),
        (
            "x.ts",
            "class Hall { #lit() {} open() {}\n  wire() { this.open = this.open.bind(this); this.#lit.call(this); this[\"open\"].apply(this, []); this.side?.open.bind(this) }\n}\nHall.prototype.open = noop; Hall.prototype.shut = function () {}; hall[\"~find\"] = async () => {}; hall.count = 1; hall.a == b\nif (typeof hall.open === \"function\" && typeof hall.open() === \"x\") { type T = typeof hall.open }\nconst { open, side: { shut, ...rest }, lamp = 1, \"quoted\": q, [key]: k } = this.halls[0], { more } = hall\nfunction taken({ open, side: { shut } }: Readonly<Hall>, { a }: { a: B }, { b }: Map<string, () => void> = {}, [c]: D) {}\nconst arrow = ({ open }: Hall): void => call({ open }, { a: 1 }); x ? { a } : b\n",
        ),
        (
            "x.ts",
            "export type Hall<T extends { a: 1 } = { a: 1 }> = {\n  readonly row: Row\n  side?: Side<T>, many: Maybe<Row>[]; open(): void; run: (a: A) => B; [key: string]: unknown\n  deep: { row: Row\n    b: B }\n} & Base & { deep: D; plain: { label: string } };\nexport type Split =\n  | { kind: 1; row: Row }\n  | { kind: 2; row: Decoy };\nexport type Wire = Bus<{ close: () => void }>; type Bare = Pick<{ a: A }, 'a'> & X; type Fn = { (a: A): B; new (a: A): C };\nexport class Box { constructor(readonly row: Row, override side: Side, private readonly both: Maybe<Row>, plain: Row) {} field: Maybe<Row> = new Row(); one: Many<Row> = make() }\nfunction f({ side: { row }, many: [first, { deep }] }: Hall, { a = 1, b: { c } = d }: X): Side<A> { const { side: { row: r }, ...rest } = host.x; return r }\nconst g = ({ side: { row } }: Hall) => row.go(); const h = (x: { row: Row; n: number }[], y: Maybe<Row>): Maybe<Row> => y;\nexport const wire = make() as Wire; export const many: Many<Row> = make(); declare const amb: Stat; const set = new Set(rows); const kept = (host.row ??= new Row()); const both = c ? new Row<A>() : new api.Side(1); type = 3; x.type = 4;",
        ),
        (
            "x.ts",
            "import { Kind, api } from './k';\nconst T = { a: 1 }; enum E { A }\nexport interface Api { open: typeof open; far: typeof ns.open; odd: typeof open[]; q?: typeof open }\nfunction f(k: any) { switch (k) { case Kind.NAME: return 1; case E.A: return T.a } if (k === Kind.B && Kind . C || Kind?.D || Kind.\n E) return Kind.F.g; Kind.h(); new Kind.I(); Kind.j = 1; Kind.K++; `${Kind.L}`; delete Kind.M; Kind.N`x`; Kind.ét; Kind/**/.O; return { [Kind.Q]: Kind.R, ...api.s } }\nclass H extends Kind.Base<Kind.P> { t: Tracker = new Full(); readonly r: Tracker = new Full(); u: A | null = new Full(); v: any = new Full(); w: Part<X> = new Full(); static readonly x: Tracker = new Full(); y: Full = new Full() }\nlet a: Tracker = new Full(); const b: Tracker = new Full(), c: Tracker = make(), d: any = make(); let e: A | B = new A(); let g: Tracker = await make();",
        ),
        (
            "x.ts",
            "export function made(): Promise<Store<A, B>> { return { get(id) { return id }, async put() {}, get size() { return 1 }, \"find\": (a) => a, count: 3, text: \"x\", on: null, pick, ...rest, [key]: f, deep: { a } } }\nconst named: Store = { get: noop, put: function () {} }; let typed: (a: A) => B = { x: y }; const plain: Map<string, A> = { a: b }\nconst cast = { get() {} } as unknown as Store, judged = { put() {} } satisfies Store; const lit = { a: 1 } as const\nclass Hall { run(): Store { const inner = () => { return { a() {} } }; return { get: () => 1 } } }\nconst either = all.get(id) || (other as Store<A>), third = small ? disk : this.store!; const maybe = all.get(id) ?? null\nconst wide = all.get(id) as Row | undefined\nconst asi = all.get(id) || other\nconst three = a ? b : c ? d : e; const bits = a | b; \n",
        ),
        (
            "x.ts",
            "type On = Parameters<Hall[\"open\"]>; const read = (x as Hall).open || (y as Hall)?.shut; f(z as Hall)\n",
        ),
    ];

    /// Text the grammar reads differently from the language; the skim leaves it to the engine.
    /// Valid forms that the grammar rejects or misreads.
    #[cfg(feature = "lang-typescript")]
    #[test]
    fn typescript_beyond_the_grammar_is_read() -> Result<(), String> {
        for source in [
            "let e: import(\"m\").Foo[] = [];\n",
            "const q = sql.raw<Row>`select`;\n",
            "new a[\"C\"]();\n",
            "async function f() { await using row = open(); using next = row.next(); }\n",
            "interface A { b?: C[]\n  extends?: D\n  in2?: E }\n",
            "function f(as: string) { return as; }\n",
            "class A { @(make()) run() {} }\n",
            "let a: typeof process.stdout.write;\n",
            "x as a.b.C;\n",
            "f<typeof import(\"x\"), A>(y);\n",
            "const v = new\nThing();\n",
            "export\n{ a };\n",
            "interface A { b?: C\n  in?: D }\n",
            "import fs = require(\"fs\");\nimport Row = shop.Row;\n",
            "async function f() { const a =\n  await // why\n  g(); }\n",
            "function f() { if (a) { import(\"b\").then((c) => { d(c); }).catch((e) => { g(e); })\n } else if (h) { i(); } }\n",
            "async function f() { await a.b<\n  C,\n  any,\n  number\n>({ c: d }); }\n",
            "module Old { export const a = 1; }\n",
        ] {
            let read =
                check_ts("x.ts", source.as_bytes()).map_err(|error| format!("{source}{error}"))?;
            read.then_some(())
                .ok_or_else(|| format!("given up: {source}"))?;
        }
        Ok(())
    }

    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    const TS_GRAMMAR_QUIRKS: &[(&str, &str)] = &[
        ("x.ts", "interface Box<in out T> { x: T }\n"),
        // A line break and a semicolon are too much for the grammar.
        (
            "x.ts",
            "interface A {\n  <T>(b: T): T;\n  <U>(b: U): U\n  <V>(b: V): V\n}\n",
        ),
        (
            "x.ts",
            "interface A {\n  <T>(b: T): T\n  <U>(b: U): U\n}\nconst a = b\n  <c\n",
        ),
        ("x.ts", "a[\"c\"]<T>();\n"),
        ("x.js", "process.env[\"X\"]();\n"),
        ("x.ts", "export { a }\nfrom \"b\";\n"),
        ("x.ts", "class C { m\n(a: A): void {} }\n"),
        ("x.ts", "const a = [.\n..b];\n"),
        ("x.ts", "const r = await .x;\n"),
        ("x.ts", "f<A().g<B>();\n"),
        ("x.ts", "new Set<string();\n"),
        ("x.ts", "let t: unique = Symbol();\n"),
        ("x.ts", "import { \"a\" } from \"a\";\n"),
        ("x.ts", "const n = 503x;\n"),
        ("x.ts", "const n = 0e ;\n"),
        ("x.ts", "type M<T> = { -readonlyX [P in keyof T]: T[P] };\n"),
        ("x.ts", "class C { get get x() { return 1; } }\n"),
        ("x.ts", "function f(): /** c */ A { return a; }\n"),
        ("x.ts", "const { x };\n"),
        ("x.ts", "const s = \"a\0b\";\n"),
        ("x.ts", "a > (b).c<D>();\n"),
        ("x.ts", "const a = b ?.5 : 1;\n"),
        ("x.mjs", "async function h() { (await (c).d); }\n"),
        ("x.mjs", "async function h() { [await (c).d]; }\n"),
        ("x.mjs", "x = await (a, b)"),
        ("x.js", "const a = require('./s' /* c */);\n"),
        ("x.js", "const a /*\n*/ = 1;\n"),
        ("x.mjs", "async function h() { async(await (c)); }\n"),
        ("x.mjs", "import { a as import } from \"x\";\n"),
    ];

    #[cfg(feature = "lang-typescript")]
    fn ts_file_type(path: &str) -> Option<FileType> {
        let ext = path.rsplit('.').next()?.to_ascii_lowercase();
        match ext.as_str() {
            "ts" | "tsx" | "mts" | "cts" | "ets" => Some(FileType::TypeScript),
            "js" | "jsx" | "mjs" | "cjs" => Some(FileType::JavaScript),
            _ => None,
        }
    }

    #[cfg(feature = "lang-typescript")]
    fn engine_parsed_ts(path: &str, source: &[u8]) -> Parsed {
        let file_type = ts_file_type(path).expect("TS fixture path");
        let (pack, language, query) =
            super::super::lang::lookup_for_source(file_type, path, Some(source)).expect("TS pack");
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &[super::super::sql::post_parse],
        )
    }

    /// Ok(true) when the TS skim produced identical facts, Ok(false) on bail.
    #[cfg(feature = "lang-typescript")]
    fn check_ts(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(file_type) = ts_file_type(path) else {
            return Ok(false);
        };
        let Some((pack, _, _)) =
            super::super::lang::lookup_for_source(file_type, path, Some(source))
        else {
            return Ok(false);
        };
        let Some(fast) = super::typescript::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed_ts(path, source)) {
            None => Ok(true),
            // The grammar does not know `<in out T>`, so there is nothing to compare with.
            Some(diff) if diff.starts_with("coverage") && states_variance(source) => Ok(false),
            Some(diff) => Err(diff),
        }
    }

    /// Whether a type parameter is marked `in` or `out`: `Box<out T>`.
    #[cfg(feature = "lang-typescript")]
    fn states_variance(source: &[u8]) -> bool {
        static MARKED: std::sync::OnceLock<Option<regex::bytes::Regex>> =
            std::sync::OnceLock::new();
        MARKED
            .get_or_init(|| regex::bytes::Regex::new(r"[<,]\s*(in|out)\s+[A-Za-z_$]").ok())
            .as_ref()
            .is_some_and(|marked| marked.is_match(source))
    }

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn variance_of_type_parameters_costs_no_file() -> std::io::Result<()> {
        let source = "interface Box<in out K, out> extends Base<K> { open(): this }\n\
                      class Shelf<out V = Row> extends Rack<V> { row(): V { return pick() } }\n\
                      type Take<in V> = (value: V) => void\nfunction pick<out extends Row>(x: out) {}\n";
        let (pack, _, _) = super::super::lang::lookup(FileType::TypeScript, "x.ts")
            .ok_or_else(|| std::io::Error::other("no pack"))?;
        let read = super::typescript::extract("x.ts", source.as_bytes(), false, true, &pack.hooks)
            .ok_or_else(|| std::io::Error::other("given up"))?;
        assert_eq!(
            read.facts.coverage,
            crate::domain::facts::Coverage::Complete
        );
        let refs: Vec<&str> = read.facts.refs.iter().map(|it| it.name.as_str()).collect();
        assert!(refs.contains(&"Base") && refs.contains(&"Rack"), "{refs:?}");
        assert_eq!(
            refs.iter().filter(|name| **name == "out").count(),
            3,
            "{refs:?}"
        );
        Ok(())
    }

    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    fn commonjs_only_identifies_stable_callables() -> std::io::Result<()> {
        use crate::domain::facts::SourceIdentityKind;

        for (source, expected) in [
            ("function run() {} module.exports = run;", Some("local:run")),
            ("module.exports = require('./run');", Some("module:./run")),
            ("module.exports = function run() {};", Some("expression:1")),
            ("function run() {} run = other; module.exports = run;", None),
            ("module.exports = require(path);", None),
            (
                "const require = load; module.exports = require('./run');",
                None,
            ),
            (
                "module.exports = require('a'); module.exports = require('b');",
                None,
            ),
            ("if (enabled) module.exports = require('a');", None),
            (
                "module.exports = function run() {}; module.exports++;",
                None,
            ),
        ] {
            let bytes = source.as_bytes();
            assert_eq!(check_ts("index.cjs", bytes), Ok(true), "{source}");
            let facts = engine_parsed_ts("index.cjs", bytes).facts;
            if expected == Some("expression:1") {
                assert_eq!(facts.symbols[1].name, "run");
                assert_eq!(facts.symbols[1].parent, None);
            }
            assert_eq!(
                facts.source_identity(SourceIdentityKind::CommonJsExport, 0),
                expected,
                "{source}"
            );
        }
        for (statement, stable) in [
            ("run();", true),
            ("function other({ value }) { return value; }", true),
            ("run = alternative;", false),
            ("function swap() { run = alternative; }", false),
            ("[run] = alternatives;", false),
            // A name of its own hides the module where it stands and nowhere else.
            ("function inner(run) { run(); }", true),
            ("try { run(); } catch (run) { report(run); }", true),
            ("function inner({ run }) { run(); }", true),
        ] {
            let source = format!("let run = require('./run');\n{statement}\n");
            let bytes = source.as_bytes();
            assert_eq!(check_ts("app.js", bytes), Ok(true), "{statement}");
            let facts = engine_parsed_ts("app.js", bytes).facts;
            assert_eq!(facts.imports.len(), 1);
            assert_eq!(
                facts.source_identity(SourceIdentityKind::CommonJsRequire, 0),
                stable.then_some("unshadowed"),
                "{statement}"
            );
        }
        Ok(())
    }

    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    fn corpus_ts_files() -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        for repo in ["axios", "express", "hono", "ky"] {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("research/corpora")
                .join(repo);
            fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    return;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if entry.file_name() != ".git" && entry.file_name() != "node_modules" {
                            walk(&path, out);
                        }
                    } else if path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            matches!(
                                ext,
                                "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs"
                            )
                        })
                    {
                        out.push(path);
                    }
                }
            }
            walk(&root, &mut files);
        }
        files.sort();
        files
    }

    /// Capture probe: `TS_PROBE_FILE=path cargo test -- --ignored ts_capture_probe` prints
    /// every javascript.scm capture with node kind and byte range.
    #[cfg(feature = "lang-javascript")]
    #[test]
    #[ignore = "development probe"]
    fn ts_capture_probe() {
        let path = std::env::var("TS_PROBE_FILE").expect("TS_PROBE_FILE");
        let source = std::fs::read(&path).expect("read probe file");
        let language: tree_sitter::Language = tree_sitter_javascript::LANGUAGE.into();
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).expect("language");
        let tree = parser.parse(&source, None).expect("parse");
        let query = tree_sitter::Query::new(
            &language,
            concat!(
                include_str!("../queries/javascript.scm"),
                include_str!("../queries/jsx.scm")
            ),
        )
        .expect("query");
        let names = query.capture_names();
        let mut cursor = tree_sitter::QueryCursor::new();
        use tree_sitter::StreamingIterator as _;
        let mut matches = cursor.matches(&query, tree.root_node(), source.as_slice());
        while let Some(found) = matches.next() {
            for capture in found.captures() {
                let node = capture.node;
                eprintln!(
                    "pat{} {} [{}..{}] {} `{}`",
                    found.pattern_index,
                    names[capture.index as usize],
                    node.start_byte(),
                    node.end_byte(),
                    node.kind(),
                    node.utf8_text(&source)
                        .unwrap_or("")
                        .chars()
                        .take(40)
                        .collect::<String>()
                        .replace('\n', " ")
                );
            }
        }
    }

    /// Single-file probe: `TS_PROBE_FILE=path cargo test -- --ignored ts_probe_file` prints
    /// the verdict.
    #[cfg(feature = "lang-typescript")]
    #[test]
    #[ignore = "development probe"]
    fn ts_probe_file() {
        let path = std::env::var("TS_PROBE_FILE").expect("TS_PROBE_FILE");
        let source = std::fs::read(&path).expect("read probe file");
        let result = check_ts(&path, &source);
        let gate = super::typescript::LAST_GATE.get();
        let at = super::typescript::LAST_BAIL.get().unwrap_or(0) as usize;
        let line = memchr::memchr_iter(b'\n', &source[..at.min(source.len())]).count() + 1;
        eprintln!("verdict: {result:?}, last check: {gate}, last token on line {line}");
    }

    /// Span probe: `TS_PROBE_FILE=path cargo test -- --ignored ts_span_probe` prints the
    /// fast and engine span lists side by side.
    #[cfg(feature = "lang-typescript")]
    #[test]
    #[ignore = "development probe"]
    fn ts_span_probe() {
        let path = std::env::var("TS_PROBE_FILE").expect("TS_PROBE_FILE");
        let source = std::fs::read(&path).expect("read probe file");
        let Some(file_type) = ts_file_type(&path) else {
            eprintln!("not a ts file");
            return;
        };
        let Some((pack, _, _)) =
            super::super::lang::lookup_for_source(file_type, &path, Some(&source))
        else {
            eprintln!("no pack");
            return;
        };
        let engine = engine_parsed_ts(&path, &source);
        let Some(fast) = super::typescript::extract(&path, &source, false, true, &pack.hooks)
        else {
            eprintln!("skim bails");
            return;
        };
        eprintln!("fast spans: {:?}", fast.spans);
        eprintln!("engine spans: {:?}", engine.spans);
    }

    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    fn differential_oracle_ts_fixtures() {
        let mut failures = Vec::new();
        for (index, (path, source)) in TS_FIXTURES.iter().enumerate() {
            let result = check_ts(path, source.as_bytes());
            if result != Ok(true) {
                failures.push(format!("fixture {index} ({path}): {result:?}"));
            }
        }
        for (path, source) in TS_GRAMMAR_QUIRKS {
            let result = check_ts(path, source.as_bytes());
            if result != Ok(false) {
                failures.push(format!("quirk {source:?} ({path}): {result:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[cfg(feature = "lang-typescript")]
    #[test]
    #[ignore = "needs READER_PROBE_ROOT"]
    fn probe_scripts() {
        for extension in ["ts", "tsx", "js", "jsx", "mjs", "mts"] {
            super::support::probe(extension, check_ts);
        }
    }

    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    fn differential_oracle_ts_corpus_sample() {
        let files = corpus_ts_files();
        let mut diffs = Vec::new();
        for path in files.iter().take(48) {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            if let Err(diff) = check_ts(&name, &source) {
                diffs.push(diff);
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    /// Full TS/JS corpus oracle with bail-share report (ignored; run with `--ignored`).
    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    #[ignore = "full-corpus differential; run with --ignored"]
    fn differential_oracle_ts_corpus_full() {
        let files = corpus_ts_files();
        assert!(!files.is_empty(), "TS corpora absent");
        let mut diffs = Vec::new();
        let mut bailed = 0usize;
        let mut matched = 0usize;
        let mut bail_ext: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            match check_ts(&name, &source) {
                Ok(true) => matched += 1,
                Ok(false) => {
                    bailed += 1;
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("?")
                        .to_owned();
                    if std::env::var_os("TS_BAILS").is_some() {
                        eprintln!("bail {name}: {}", bail_context(&source));
                    }
                    *bail_ext.entry(ext).or_default() += 1;
                }
                Err(diff) => diffs.push(format!("{name}: {diff}")),
            }
        }
        let total = files.len().max(1);
        eprintln!(
            "ts differential: {} files, {} identical, {} bail ({:.1}%), {} diffs; bail by ext: {:?}",
            files.len(),
            matched,
            bailed,
            bailed as f64 * 100.0 / total as f64,
            diffs.len(),
            bail_ext,
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    /// Source around the last token the skim read before it bailed, marked `>>`; a file refused
    /// before or after parsing has none.
    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    fn bail_context(source: &[u8]) -> String {
        let Some(byte) = super::typescript::LAST_BAIL.take() else {
            return format!("refused by {}", super::typescript::LAST_GATE.get());
        };
        let byte = byte as usize;
        let text = |from: usize, to: usize| {
            String::from_utf8_lossy(&source[from..to.min(source.len())])
                .replace(['\n', '\t', '\r'], " ")
        };
        let gate = super::typescript::LAST_GATE.get();
        format!(
            "{gate}: {}>>{}",
            text(byte.saturating_sub(60), byte),
            text(byte, byte + 60)
        )
    }

    /// Real-world JavaScript recall/correctness measurement on the large tree: byte-weighted
    /// skim verdicts over every `.js`/`.cjs`/`.mjs` file, or the ones with the extensions
    /// `JS_PROBE_EXTENSIONS` (`ts,mts`), under `/Applications` or the directory `JS_PROBE_ROOT`,
    /// with bail classes grouped by the source around the bail position.
    /// Measurement harness for the skim recall tasks; ignored by default.
    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    #[ignore = "large-tree measurement probe; run with --ignored"]
    fn probe_js_bails_applications() {
        use rayon::prelude::*;
        let root = std::env::var_os("JS_PROBE_ROOT").unwrap_or_else(|| "/Applications".into());
        let root = std::path::Path::new(&root);
        let extensions =
            std::env::var("JS_PROBE_EXTENSIONS").unwrap_or_else(|_| "js,cjs,mjs".to_owned());
        let extensions: Vec<&str> = extensions.split(',').collect();
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        fn walk(dir: &std::path::Path, extensions: &[&str], out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, extensions, out);
                } else if path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extensions.contains(&extension))
                {
                    out.push(path);
                }
            }
        }
        walk(root, &extensions, &mut paths);
        paths.sort();
        let sample: Vec<&std::path::PathBuf> = paths.iter().collect();
        let results: Vec<String> = sample
            .par_iter()
            .map(|path| {
                let name = path.to_string_lossy().into_owned();
                let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                if size > crate::domain::role::large_limit(&name) {
                    return format!("skip-large\t{size}\t{name}");
                }
                let Ok(source) = std::fs::read(path) else {
                    return format!("skip-unreadable\t0\t{name}");
                };
                let bytes = source.len();
                let classification =
                    crate::domain::role::classify(&crate::domain::role::FileFacts {
                        path: &name,
                        size,
                        content: Some(&source),
                        cpp_sibling: false,
                    });
                if !classification.role.is_extracted() {
                    return format!("skip-not-extracted\t{bytes}\t{name}");
                }
                match check_ts(&name, &source) {
                    Ok(true) => format!("identical\t{bytes}\t{name}"),
                    Ok(false) => {
                        format!("bail\t{bytes}\t{}\t{name}", bail_context(&source))
                    }
                    Err(diff) => format!("diff\t{bytes}\t{diff}\t{name}"),
                }
            })
            .collect();
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut bytecounts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut classes: std::collections::HashMap<String, (usize, usize)> =
            std::collections::HashMap::new();
        let mut diffs = Vec::new();
        let mut bails = Vec::new();
        for row in &results {
            let mut parts = row.split('\t');
            let tag = parts.next().unwrap_or("?").to_owned();
            let bytes: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            *counts.entry(tag.clone()).or_default() += 1;
            *bytecounts.entry(tag.clone()).or_default() += bytes;
            if tag == "bail" {
                let text = parts.next().unwrap_or("").to_owned();
                let entry = classes.entry(text).or_default();
                entry.0 += 1;
                entry.1 += bytes;
                bails.push(row.clone());
            }
            if tag == "diff" {
                diffs.push(row.clone());
            }
        }
        let mut families: std::collections::HashMap<String, (usize, usize, String)> =
            std::collections::HashMap::new();
        for row in &diffs {
            let mut parts = row.splitn(4, '\t');
            let _ = parts.next();
            let bytes: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let detail = parts.next().unwrap_or("");
            let family = detail
                .split(|c: char| c == ':' || c == '[' || c.is_whitespace())
                .next()
                .unwrap_or("?")
                .to_owned();
            let entry = families.entry(family).or_insert((0, 0, row.clone()));
            entry.0 += 1;
            entry.1 += bytes;
        }
        let mut families: Vec<(String, (usize, usize, String))> = families.into_iter().collect();
        families.sort_by_key(|row| std::cmp::Reverse(row.1.0));
        let mut classes: Vec<(String, (usize, usize))> = classes.into_iter().collect();
        classes.sort_by_key(|row| std::cmp::Reverse(row.1.1));
        eprintln!(
            "apps js probe: {} walked, {} sampled",
            paths.len(),
            sample.len()
        );
        eprintln!("verdicts files: {:?}", counts);
        eprintln!("verdicts bytes: {:?}", bytecounts);
        for (family, (count, bytes, example)) in &families {
            eprintln!("diff-family {count}x {bytes}B: {family} :: {example}");
        }
        for (class, (count, bytes)) in classes.iter().take(30) {
            eprintln!("bail-class {count}x {bytes}B: {class}");
        }
        for diff in &diffs {
            eprintln!("DIFF: {diff}");
        }
        for bail in &bails {
            eprintln!("example {bail}");
        }
    }

    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    fn differential_oracle_ts_mutations() -> Result<(), String> {
        mutations_agree(TS_FIXTURES, b"{}", check_ts)
    }

    /// Token mutations of the corpus files: a deleted, replaced or inserted token, or a line
    /// break between two tokens, must give the engine's facts or a bail.
    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    #[ignore = "full-corpus differential; run with --ignored"]
    fn differential_oracle_ts_corpus_mutations() {
        const PER_FILE: usize = 40;
        let files = corpus_ts_files();
        assert!(!files.is_empty(), "TS corpora absent");
        let mut diffs = Vec::new();
        let mut counts = [0usize; 2];
        for (index, path) in files.iter().enumerate() {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            if source.len() > 12_000 || check_ts(&name, &source) != Ok(true) {
                continue;
            }
            let tokens: Vec<_> = super::lexer::Lexer::new_ts(&source).collect();
            let mut seed = index as u64 + 88_172_645_463_325_252;
            let mut random = |bound: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % bound.max(1) as u64) as usize
            };
            let mut mutant = Vec::with_capacity(source.len() + 1);
            for _ in 0..PER_FILE {
                if tokens.is_empty() {
                    break;
                }
                let target = tokens[random(tokens.len())];
                let other = tokens[random(tokens.len())];
                let range = target.start as usize..target.end as usize;
                let other = &source[other.start as usize..other.end as usize];
                let kind = random(4);
                mutant.clear();
                mutant.extend_from_slice(&source[..range.start]);
                match kind {
                    0 => {}
                    1 => mutant.extend_from_slice(other),
                    2 => mutant.push(b'\n'),
                    _ => {
                        mutant.extend_from_slice(other);
                        mutant.push(b' ');
                    }
                }
                let tail = if kind < 2 { range.end } else { range.start };
                mutant.extend_from_slice(&source[tail..]);
                match check_ts(&name, &mutant) {
                    Ok(identical) => counts[usize::from(identical)] += 1,
                    Err(diff) => {
                        let at = target.start as usize;
                        let shown = &mutant[at.saturating_sub(20)..mutant.len().min(at + 40)];
                        diffs.push(format!(
                            "{name} kind {kind} at {at}: {diff}\n{}",
                            String::from_utf8_lossy(shown)
                        ));
                    }
                }
            }
        }
        eprintln!(
            "ts corpus mutations: {} identical, {} bail, {} diffs",
            counts[1],
            counts[0],
            diffs.len()
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    /// Paired single-thread extraction throughput on the frozen TS/JS corpora:
    /// fast skim vs tree-sitter engine over the same bytes, best of 3 rounds.
    #[cfg(all(feature = "lang-typescript", feature = "lang-javascript"))]
    #[test]
    #[ignore = "throughput measurement"]
    fn ts_throughput_paired() {
        let files = corpus_ts_files();
        let mut sources: Vec<(String, Vec<u8>)> = Vec::new();
        let mut total = 0usize;
        let (pack, _, _) =
            super::super::lang::lookup_for_source(FileType::TypeScript, "x.ts", None)
                .expect("TS pack");
        // A bail costs the engine run as well, so only accepted files measure the skim.
        for path in &files {
            if let Ok(source) = std::fs::read(path) {
                let name = path.to_string_lossy().into_owned();
                if super::typescript::extract(&name, &source, false, true, &pack.hooks).is_some() {
                    total += source.len();
                    sources.push((name, source));
                }
            }
        }
        let run = |fast: bool| -> f64 {
            let start = std::time::Instant::now();
            for (path, source) in &sources {
                if fast {
                    std::hint::black_box(super::typescript::extract(
                        path,
                        source,
                        false,
                        true,
                        &pack.hooks,
                    ));
                } else {
                    std::hint::black_box(engine_parsed_ts(path, source));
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
        eprintln!("ts throughput: {} files, {mb:.2} MB", sources.len());
        eprintln!("fast  : {fast_best:.3}s ({:.1} MB/s)", mb / fast_best);
        eprintln!("engine: {engine_best:.3}s ({:.1} MB/s)", mb / engine_best);
        eprintln!("ratio : {:.1}x", engine_best / fast_best);
    }
}

#[cfg(all(test, feature = "lang-python"))]
#[allow(clippy::expect_used)]
mod tests_python {
    use super::support::first_difference;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};

    const PY_FIXTURES: &[(&str, &str)] = &[
        (
            "formats.py",
            "WIDTH = 3\nclass A:\n    def f(self, prefix, items):\n        a = f\"{prefix:>{self.width}}{self.other}\"\n        b = f\"{prefix:>{WIDTH}.{self.places()}}\" f\"{self.x!r:>{self.y + 1}}\"\n        return f\"{a:{load(b).size}}\"\n",
        ),
        (
            "generic.py",
            "type Rows[T: Row] = list[T]\ntype Alias = Row\nclass Box[T, *Ts](Base):\n    def load[U: Row](self, x: U, *, y=f\"a{z!r:>{w}}b\") -> U:\n        return x\n",
        ),
        (
            "heads.py",
            "class A:\n    def a(self, b=f\"c ({d.e})\", f='g' f'{h}'):\n        pass\n    def i(self, j=f\"\"\"{k}\"\"\"):\n        pass\n",
        ),
        (
            "loops.py",
            "def f(a, b):\n    for x in a, *b:\n        g(x)\n    for y, in a:\n        y **= 2, 3\n    with (open(a) as c, open(b),):\n        *d, e = c, *b\n    k = l, m = e\n    yield a, b or c\n    return a, *b\n",
        ),
        (
            "formats.py",
            "x = f\"{a:>{b}} {c:.{d}f}{e:#x}{g[1:2]:{h}.{i}}{j(k=l):%Y-%m}\"\ny = 'a'\n'doc'\nz = r\"\"\"\\\n\"\"\"\ndef t():\n    'b' 'c'\n",
        ),
        (
            "targets.py",
            "def move(box, items):\n    first, (box.key, _) = items\n    box.count += 2\n    del box.left, box.right\n    for box.row, box.col in items:\n        box.cache[box.key] = box.row\n    box.owner.name = box.key\n",
        ),
        (
            "x.py",
            "import os\nimport sys as system\nfrom collections import OrderedDict, defaultdict\nfrom ..pkg.sub import thing as alias\nfrom . import sibling\n__all__ = [\"run\"]\n",
        ),
        (
            "x.py",
            "\"\"\"Module docstring.\"\"\"\n\nCONSTANT = 42\nnames = [\"a\"]\n\n\ndef run(items, limit=10, *args, **kwargs):\n    \"\"\"Run it.\"\"\"\n    total = 0\n    for item in items:\n        total += helper(item)\n    return total\n\n\nclass Worker:\n    \"\"\"A worker.\"\"\"\n\n    kind = \"plain\"\n\n    def __init__(self, name):\n        self.name = name\n        self.cache = {}\n\n    @property\n    def label(self):\n        return self.name.upper()\n\n    async def fetch(self, url):\n        return await client.get(url)\n",
        ),
        (
            "x.py",
            "from dataclasses import dataclass\n\n\n@dataclass\nclass Point:\n    x: int\n    y: int = 0\n    label: str = \"p\"\n\n\ndef reset(point):\n    point.x = 0\n    del point.y\n    return lambda value: value + point.x\n",
        ),
        (
            "x.py",
            "import os\n\nquery = \"SELECT id FROM users WHERE id = %s\"\nrows = db.execute(query, (1,))\ndirect = db.execute(\"DELETE FROM t WHERE x = 1\")\nhost = os.environ.get(\"HOST\", \"localhost\")\nflag = os.getenv(\"FLAG\")\ntext = f\"host={host} rows={len(rows)}\"\n",
        ),
        (
            "x.py",
            "def outer():\n    count = 0\n\n    def inner(step):\n        nonlocal count\n        count += step\n        return count\n\n    return inner\n\n\ndef configure():\n    global settings\n    settings = {}\n    try:\n        import ujson as json\n    except ImportError:\n        import json\n    return json\n",
        ),
        (
            "x.py",
            "def classify(value):\n    match value:\n        case int() as number if number > 0:\n            return \"pos\"\n        case [first, *rest]:\n            return first\n        case {\"kind\": kind}:\n            return kind\n        case _:\n            return None\n",
        ),
        (
            "x.py",
            "pairs = [(k, v) for k, v in data.items() if v]\nsquares = {n * n for n in range(10)}\nlookup = {k: len(k) for k in names}\ngen = (str(n) for n in numbers if n > 0)\nfirst = next(gen, None)\nresult = value if cond else fallback(*pairs, key=literal[0], extra=True)\n",
        ),
        (
            "x.py",
            "class Handler:\n    def __call__(self, event, context=None):\n        with open(event[\"path\"]) as handle:\n            body = handle.read()\n        while body:\n            body = body.strip()\n            break\n        else:\n            body = \"\"\n        return self.serve(body)\n\n    @staticmethod\n    def make():\n        return Handler()\n\n    @classmethod\n    def create(cls):\n        return cls()\n",
        ),
        (
            "x.py",
            "if TYPE_CHECKING:\n    from typing import Protocol\n\n\nclass Service(Protocol):\n    def start(self) -> None: ...\n\n\nasync def main():\n    service = Service()\n    await service.start()\n    assert service is not None, \"missing\"\n    raise RuntimeError(\"boom\")\n",
        ),
        ("x.py", "from __future__ import annotations\nimport os\n"),
        ("x.py", "x = a @ b\n"),
        (
            "x.py",
            "a, *rest = values\na[0] = first\nobj.attr.sub = third\nx: int\nx = 1\ny: list[int] = []\ntotal = 0\ntotal |= mask\ntotal <<= 2\n",
        ),
        (
            "x.py",
            "@app.route(\"/items\", methods=[\"GET\"])\ndef listing():\n    return jsonify(items=[1, 2])\n\n\ndef chained():\n    return builder().with_name(\"x\").build().finish()\n",
        ),
        (
            "x.py",
            "def outer():\n    class Inner:\n        def method(self):\n            return helper()\n\n    return Inner\n\n\ndef typed(items: list[dict]) -> dict[str, int]:\n    return {str(k): v for k, v in items}\n",
        ),
        (
            "x.py",
            "class C:\n    def __enter__(self) -> C:\n        self = C()\n        return self\n\n    def __exit__(self, kind, value, trace):\n        return False\n\n\ndef f():\n    with C() as value:\n        return value.missing\n",
        ),
        (
            "callbacks.py",
            "def target(): pass\ndef outer():\n    def target(): pass\n    def inner():\n        global target\n        dispatch([target])\n    def other():\n        nonlocal target\n        dispatch([target])\ndef change():\n    global target\n    target = 1\n    dispatch([target])\ndef replaced(): pass\nreplaced = 1\ndef use_replaced():\n    global replaced\n    dispatch([replaced])\n",
        ),
    ];

    /// Sources the skim must refuse (Ok(false)): constructs outside its grammar subset.
    const PY_QUIRKS: &[&str] = &["x = (\n"];

    fn engine_parsed_py(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            super::super::lang::lookup_for_source(FileType::Python, path, Some(source))
                .expect("Python pack");
        let post_parse = [super::super::sql::post_parse as engine::PostParse];
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        )
    }

    /// Ok(true) identical, Ok(false) bail, Err(first difference).
    fn check_py(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some((pack, _, _)) =
            super::super::lang::lookup_for_source(FileType::Python, path, Some(source))
        else {
            return Ok(false);
        };
        let Some(fast) = super::python::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed_py(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(format!("{path}: {diff}")),
        }
    }

    #[test]
    fn differential_oracle_python_fixtures() {
        let mut failures = Vec::new();
        for (index, (path, source)) in PY_FIXTURES.iter().enumerate() {
            let result = check_py(path, source.as_bytes());
            if result != Ok(true) {
                failures.push(format!("fixture {index} ({path}): {result:?}"));
            }
        }
        for source in PY_QUIRKS {
            let result = check_py("x.py", source.as_bytes());
            if result != Ok(false) {
                failures.push(format!("quirk {source:?}: {result:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn python_bare_tuples_respect_logical_lines() -> std::io::Result<()> {
        use crate::domain::corpus::FileRecord;
        use crate::domain::facts::Coverage;
        use crate::domain::role::Role;

        for source in [
            "def move():\n    first,",
            "def move():\n    return first,\n",
            "def move():\n    result = first,\n",
            "def move():\n    del box.left,\n",
            "def move():\n    first, = items\n",
            "for (box.row,\n     box.col) in items:\n    emit(box.row)\n",
            "for box.row \\\n    , box.col in items:\n    emit(box.col)\n",
        ] {
            assert_eq!(check_py("move.py", source.as_bytes()), Ok(true), "{source}");
        }

        for statement in [
            "for\n*rest, box.col in items: emit()",
            "for box.row in\nyield source: emit()",
            "for box.row # interrupted\n, box.col in items: emit()",
            "for box.row\n, box.col in items: emit()",
            "for box.row,\nbox.col in items: emit()",
            "for box.row\nin items: emit()",
            "for box.row in items\n: emit()",
            "del box.left\n, box.right",
            "return first\n, second",
            "result = first\n, second",
        ] {
            let source = format!("def move():\n    {statement}\n");
            let file = FileRecord {
                path: "move.py".to_owned(),
                size: source.len() as u64,
                mtime_ns: 0,
                identity: None,
                hash: 0,
                role: Role::Src,
                file_type: Some(FileType::Python),
            };
            assert_eq!(
                check_py(&file.path, source.as_bytes()),
                Ok(false),
                "{source}"
            );
            let facts = crate::extract::extract(&file, source.as_bytes());
            assert_eq!(facts.coverage, Coverage::ParseErrors, "{source}");
        }
        Ok(())
    }

    #[test]
    fn python_import_and_resource_evidence_agrees_across_parsers() -> std::io::Result<()> {
        use crate::domain::facts::SourceIdentityKind;

        let resources = r#"from contextlib import contextmanager, asynccontextmanager
from typing import Iterator, AsyncIterator
import providers

@contextmanager
def session() -> Iterator[Resource]:
    item = open_session()
    try:
        yield item
    finally:
        item.close()

@asynccontextmanager
async def remote() -> AsyncIterator[providers.Resource]:
    async with providers.acquire() as client:
        yield client

@contextmanager
def invalid() -> Iterator[Resource]:
    return Resource()

def sync():
    with session() as item:
        item.send()

async def submit():
    async with remote() as client:
        await client.send()
"#;
        let imports = r#"from portable import encode as slow
try:
    from native import encode
except ImportError:
    encode = slow

def dispatch(payload):
    return encode(payload)

def replaced(payload):
    encode = wrap()
    return encode(payload)
"#;
        let scopes = r#"import typing
if typing.TYPE_CHECKING:
    from models import Row
try:
    from backend import lookup
except ImportError:
    lookup = None

def dispatch(value):
    try:
        from backend import publish
    except ImportError:
        publish = None
    if publish:
        publish(value)
    return lookup(value)

def local(flag):
    if flag:
        from left import read
        return read()
    from right import read
    return read()
"#;
        for (path, source) in [
            ("resources.py", resources),
            ("imports.py", imports),
            ("scopes.py", scopes),
        ] {
            assert_eq!(check_py(path, source.as_bytes()), Ok(true), "{path}");
        }
        let facts = engine_parsed_py("resources.py", resources.as_bytes()).facts;
        let identities: Vec<_> = facts
            .symbols
            .iter()
            .enumerate()
            .filter_map(|(index, symbol)| {
                let identity = facts
                    .source_identity(SourceIdentityKind::PythonContextManager, index as u32)?;
                Some((symbol.name.as_str(), identity))
            })
            .collect();
        assert_eq!(
            identities,
            [
                ("session", "sync:Resource"),
                ("remote", "async:providers.Resource")
            ]
        );
        let facts = engine_parsed_py("imports.py", imports.as_bytes()).facts;
        let fallbacks: Vec<_> = facts
            .refs
            .iter()
            .enumerate()
            .filter_map(|(index, reference)| {
                let pair = facts.source_identity(
                    SourceIdentityKind::PythonCallableImportFallback,
                    index as u32,
                )?;
                Some((reference.name.as_str(), reference.line, pair))
            })
            .collect();
        assert_eq!(fallbacks, [("encode", 8, "1:0")]);
        Ok(())
    }

    #[test]
    fn python_annotation_lists_are_types_and_runtime_lists_are_values() -> std::io::Result<()> {
        use crate::domain::facts::RefKind;
        let source = r#"from typing import Callable as Handler
class Service:
    def __init__(self, send: Handler[[Row, str], bool]):
        self.send: Handler[[Row, str], bool] = send
    def update(self, f: typing.Callable[[pkg.Row, list[Row] | None], Row] | None) -> Handler[..., Row]:
        consume([Row])
"#;
        let path = "service.py";
        let bytes = source.as_bytes();
        let (pack, _, _) =
            super::super::lang::lookup_for_source(FileType::Python, path, Some(bytes))
                .ok_or_else(|| std::io::Error::other("Python pack"))?;
        let fast = super::python::extract(path, bytes, false, true, &pack.hooks)
            .ok_or_else(|| std::io::Error::other("unexpected fallback"))?;
        for parsed in [fast, engine_parsed_py(path, bytes)] {
            let mut rows: Vec<_> = parsed
                .facts
                .refs
                .iter()
                .filter(|r| r.name.as_str() == "Row")
                .map(|r| (r.line, r.byte as usize, r.kind, r.qualifier.as_deref()))
                .collect();
            rows.sort_unstable_by_key(|row| row.1);
            let expected: Vec<_> = source
                .match_indices("Row")
                .map(|(byte, _)| {
                    let line = source[..byte].lines().count() as u32;
                    let kind = if line == 6 {
                        RefKind::Value
                    } else {
                        RefKind::Type
                    };
                    (
                        line,
                        byte,
                        kind,
                        source[..byte].ends_with("pkg.").then_some("pkg"),
                    )
                })
                .collect();
            assert_eq!(rows, expected);
        }
        Ok(())
    }

    #[test]
    fn python_patterns_and_containers_match_the_engine() -> std::io::Result<()> {
        let mut errors = Vec::new();
        for source in [
            r#"def update(values, rows):
    return {**values, "records": [item.name for item in rows if item.active],
            "limits": {first(), last(), *others()}, **options()}
"#,
            r#"def project(rows, start, stop, stride):
    seen = {key(row): value(row) for row in rows if good(row)}
    return rows[start():stop():stride()], rows[..., 1::2], seen
"#,
            r#"def select(event):
    match event:
        case {"id": key, "items": [first, *rest], **more} if valid(key):
            return deliver(first, rest, more)
        case Failure(reason=code) | Retry(reason=code):
            return retry(code)
        case _:
            return discard()
"#,
            r#"from typing import Callable, Optional, Tuple
class Service:
    def __init__(self, send: Callable[[Row, str], bool]):
        self.send: Callable[[Row, str], bool] = send
        self.last: Optional[Tuple[Row, str]] = None

    def process(self, row: Row, **kwargs):
        self.last = (row, kwargs["name"])
        return self.send(*self.last)
"#,
            r#"import typing as t
if t.TYPE_CHECKING:
    class Base(Generic[T]):
        pass
class Manager(Base, metaclass=Meta):
    def load(self, f: t.Callable[..., Row]):
        self.items: queue.Queue = self.make()
        self.token = value = next_token()
        return [*dict.fromkeys(self.items)]
def dispatch():
    item = 1  # only this statement
    @register(mode)  # registration
    def callback(): return item
    return callback
"#,
            r#"def stream(rows):
    for (name, *values) in rows:
        try:
            yield from expand(name, *values)
        except (ValueError, KeyError) as error:
            raise DecodeError(name) from error
        finally:
            release(values)
"#,
            r#"from api import run
from typing import TYPE_CHECKING
if TYPE_CHECKING:
    from package import Model
def handler(rows):
    def reset():
        global run
        run = fallback
    return [run(row) for run, row in rows]
"#,
        ] {
            match check_py("pipeline.py", source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => errors.push(format!("unexpected fallback for {source}")),
                Err(diff) => errors.push(format!("{source}{diff}")),
            }
        }
        assert!(errors.is_empty(), "{}", errors.join("\n"));
        Ok(())
    }

    fn corpus_py_files() -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        for root in [
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("research/corpora/httpx"),
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("research/upstream/graphify/graphify"),
        ] {
            fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    return;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if entry.file_name() != ".git" && entry.file_name() != "__pycache__" {
                            walk(&path, out);
                        }
                    } else if path.extension().and_then(|ext| ext.to_str()) == Some("py") {
                        out.push(path);
                    }
                }
            }
            walk(&root, &mut files);
        }
        files.sort();
        files
    }

    #[test]
    #[ignore = "needs READER_PROBE_ROOT"]
    fn probe_projects() {
        super::support::probe("py", check_py);
    }

    #[test]
    #[ignore = "corpus differential oracle"]
    fn differential_oracle_python_corpus() {
        let files = corpus_py_files();
        assert!(!files.is_empty(), "Python corpus is missing");
        let (mut identical, mut bailed, mut differing) = (0usize, 0usize, 0usize);
        let mut reports = Vec::new();
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            match check_py(&name, &source) {
                Ok(true) => identical += 1,
                Ok(false) => bailed += 1,
                Err(diff) => {
                    differing += 1;
                    if reports.len() < 20 {
                        reports.push(diff);
                    }
                }
            }
        }
        eprintln!(
            "python corpus: {identical} identical, {bailed} bailed, {differing} differing of {} files",
            files.len()
        );
        assert_eq!(differing, 0, "{}", reports.join("\n"));
    }

    #[test]
    #[ignore = "mutation differential oracle"]
    fn differential_oracle_python_mutations() {
        let mut failures = Vec::new();
        let (mut identical, mut bailed) = (0usize, 0usize);
        for (index, (path, source)) in PY_FIXTURES.iter().enumerate() {
            super::support::fixture_mutations(source.as_bytes(), |variant| {
                match check_py(path, variant) {
                    Ok(true) => identical += 1,
                    Ok(false) => bailed += 1,
                    Err(diff) => failures.push(format!(
                        "fixture {index}: {diff} in {:?}",
                        String::from_utf8_lossy(variant)
                    )),
                }
                true
            });
        }
        eprintln!(
            "python mutations: {identical} identical, {bailed} bailed, {} differing",
            failures.len()
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Paired single-thread extraction throughput on the Python corpora (accepted files only).
    #[test]
    #[ignore = "throughput measurement"]
    fn python_throughput_paired() {
        let files = corpus_py_files();
        let mut sources: Vec<(String, Vec<u8>)> = Vec::new();
        let mut total = 0usize;
        let (pack, _, _) = super::super::lang::lookup_for_source(FileType::Python, "x.py", None)
            .expect("Python pack");
        for path in &files {
            if let Ok(source) = std::fs::read(path) {
                let name = path.to_string_lossy().into_owned();
                if super::python::extract(&name, &source, false, true, &pack.hooks).is_some() {
                    total += source.len();
                    sources.push((name, source));
                }
            }
        }
        eprintln!(
            "python throughput: {} accepted of {} files",
            sources.len(),
            files.len()
        );
        let run = |fast: bool| -> f64 {
            let start = std::time::Instant::now();
            for (path, source) in &sources {
                if fast {
                    std::hint::black_box(super::python::extract(
                        path,
                        source,
                        false,
                        true,
                        &pack.hooks,
                    ));
                } else {
                    std::hint::black_box(engine_parsed_py(path, source));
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
        eprintln!("python throughput: {mb:.2} MB");
        eprintln!("fast  : {fast_best:.3}s ({:.1} MB/s)", mb / fast_best);
        eprintln!("engine: {engine_best:.3}s ({:.1} MB/s)", mb / engine_best);
        eprintln!("ratio : {:.1}x", engine_best / fast_best);
    }
}

#[cfg(all(test, feature = "lang-rust"))]
#[allow(clippy::expect_used)]
mod tests_rust {
    use super::support::first_difference;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};

    const RS_FIXTURES: &[(&str, &str)] = &[
        (
            "x.rs",
            "pub mod one { pub fn alpha() -> u32 { 1 } }\n\nmod declared;\n\npub mod two {\n    pub fn beta() -> u32 {\n        2\n    }\n}\n\npub(in crate::extract) fn restricted() {}\n\nfn walk(limit: usize) -> (usize, u32) {\n    loop {\n        if limit > 1 {\n            break (limit, one::alpha());\n        }\n    }\n}\n\nfn pick(cond: bool) -> usize {\n    let joined = if cond { one::alpha() } else { two::beta() }.min(3);\n    let finder = packedpair::Finder::<u8>::new(2);\n    let matched = match joined {\n        1 => one::alpha(),\n        _ => two::beta(),\n    }.max(finder);\n    matched as usize\n}\n",
        ),
        (
            "x.rs",
            "use std::collections::HashMap;\nuse std::io::{self, Read};\n\npub const LIMIT: usize = 10;\nstatic mut COUNTER: u32 = 0;\n\npub fn total(items: &[i32], factor: i32) -> i32 {\n    let mut sum = 0;\n    for item in items {\n        sum += item * factor;\n    }\n    let doubled: i32 = compute(sum);\n    if doubled > LIMIT as i32 {\n        return doubled;\n    }\n    helper::clamp(doubled)\n}\n\nfn compute(value: i32) -> i32 {\n    value * 2\n}\n",
        ),
        (
            "x.rs",
            "pub struct Point<T> {\n    pub x: T,\n    pub y: T,\n    label: String,\n}\n\npub struct Pair(i32, String);\n\npub struct Unit;\n\npub enum Shape {\n    Circle(f64),\n    Rect { w: f64, h: f64 },\n    Unit,\n}\n\npub union IntOrFloat {\n    i: i32,\n    f: f32,\n}\n\npub type Meters = f64;\n\npub trait Drawable: std::fmt::Debug {\n    fn draw(&self) -> String;\n    fn area(&self) -> f64 {\n        0.0\n    }\n}\n\nimpl<T: Clone> Drawable for Point<T> {\n    fn draw(&self) -> String {\n        self.label.clone()\n    }\n}\n\nimpl<T> Point<T> {\n    pub fn new(x: T, y: T) -> Self {\n        Point { x, y, label: String::new() }\n    }\n}\n",
        ),
        (
            "x.rs",
            "pub fn first<T: Iterator<Item = i32>>(iter: T) -> Option<i32>\nwhere\n    T: Clone,\n{\n    iter.into_iter().next()\n}\n\npub fn convert<V>(value: V) -> Vec<String>\nwhere\n    V: std::fmt::Display + Send,\n{\n    vec![format!(\"{value}\")]\n}\n\nstruct Store<K: Eq + std::hash::Hash, V> {\n    map: std::collections::HashMap<K, V>,\n}\n\nimpl<K: Eq + std::hash::Hash, V> Store<K, V> {\n    pub fn get(&self, key: &K) -> Option<&V> {\n        self.map.get(key)\n    }\n}\n",
        ),
        (
            "x.rs",
            "macro_rules! make_getter {\n    ($name:ident) => {\n        fn $name() -> i32 {\n            1\n        }\n    };\n}\n\npub fn load() -> String {\n    let path = std::env::var(\"CONFIG_PATH\").unwrap_or_default();\n    let fallback = env!(\"FALLBACK_MODE\");\n    let maybe = option_env!(\"MAYBE_MODE\");\n    assert_eq!(path.len(), fallback.len());\n    println!(\"loaded {path}\");\n    path\n}\n",
        ),
        (
            "x.rs",
            "pub fn classify(result: Result<Option<i32>, String>, items: &Vec<i32>) -> i32 {\n    let mut total = 0;\n    for &item in items {\n        total += item;\n    }\n    for name in items.iter() {\n        total += name;\n    }\n    match result {\n        Ok(Some(value)) => value,\n        Ok(None) => 0,\n        Err(message) => message.len() as i32,\n    }\n}\n\npub fn unwrap_pair(pair: Option<(i32, i32)>) -> i32 {\n    if let Some((a, b)) = pair {\n        return a + b;\n    }\n    let (first, second) = (1, 2);\n    first + second\n}\n",
        ),
        (
            "x.rs",
            "//! Module docs.\n// Copyright line.\nuse std::path::Path;\n\n/// Reads a config file.\n/// Second line.\n#[cfg(unix)]\npub fn read_config(path: &Path) -> String {\n    let raw = std::fs::read_to_string(path).unwrap();\n    let text = r#\"raw \"quoted\" text\"#;\n    let bytes = b\"byte string\";\n    let ch = 'x';\n    let esc = '\\n';\n    let uni = 'é';\n    /* nested /* comment */ still comment */\n    format!(\"{raw}{bytes:?}{ch}{esc}{uni}\")\n}\n\n#[cfg(not(unix))]\npub fn read_config(path: &Path) -> String {\n    String::new()\n}\n\n#[test]\nfn reads_default() {\n    assert_eq!(read_config(Path::new(\"x\")), \"y\");\n}\n",
        ),
        (
            "x.rs",
            "pub use std::collections::{HashMap, BTreeMap as Map};\npub use crate::core::Thing;\nuse super::sibling::helper;\nextern crate alloc;\n\npub fn use_it() {\n    let _ = helper();\n}\n",
        ),
        (
            "x.rs",
            "pub fn chain(value: i32) -> i32 {\n    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.method(value)\n}\n",
        ),
    ];

    /// Sources the skim must refuse (Ok(false)): constructs outside its grammar subset.
    // Rooted type paths (`::std::vec::Vec<u8>` in type position) bail to
    // the engine; the skim type parser does not consume a leading `::`.
    /// Left to the grammar: trait objects of the 2015 edition without `dyn`.
    const RS_QUIRKS: &[&str] = &["impl Run for Send + Sync {\n    fn run(&self) {}\n}\n"];

    fn engine_parsed_rs(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            super::super::lang::lookup_for_source(FileType::Rust, path, Some(source))
                .expect("Rust pack");
        let mut parsed = engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &[],
        );
        let text = String::from_utf8_lossy(source);
        let words = super::lexer::Lexer::new_rs(text.as_bytes());
        crate::extract::rust_values::add(&text, words, &mut parsed);
        parsed
    }

    /// Ok(true) identical, Ok(false) bail, Err(first difference).
    fn check_rs(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some((pack, _, _)) =
            super::super::lang::lookup_for_source(FileType::Rust, path, Some(source))
        else {
            return Ok(false);
        };
        let Some(fast) = super::rust::extract(path, source, false, false, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed_rs(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(format!("{path}: {diff}")),
        }
    }

    #[test]
    fn rust_generic_method_on_branch_value() {
        let source = b"fn choose(flag: bool, a: A, b: A) {
            let matched = match flag { true => a, false => b }.collect::<Vec<_>>();
            let chosen = if flag { a } else { b }.convert::<T>().finish();
            let plain = convert::<T>(if flag { a } else { b });
        }";
        let parsed = engine_parsed_rs("choices.rs", source);
        let binding = |name: &str| {
            parsed
                .facts
                .bindings
                .iter()
                .find(|local| local.name == name)
                .map(|local| local.type_name.as_str())
        };
        let unknown = Some(crate::domain::facts::PATTERN_BINDING);
        assert_eq!(binding("matched"), unknown);
        assert_eq!(binding("chosen"), unknown);
        assert_eq!(binding("plain"), Some(""));
        assert_eq!(check_rs("choices.rs", source), Ok(true));
    }

    #[test]
    fn differential_oracle_rust_fixtures() {
        let mut failures = Vec::new();
        for (index, (path, source)) in RS_FIXTURES.iter().enumerate() {
            let result = check_rs(path, source.as_bytes());
            if result != Ok(true) {
                failures.push(format!("fixture {index} ({path}): {result:?}"));
            }
        }
        for source in RS_QUIRKS {
            let result = check_rs("x.rs", source.as_bytes());
            if result != Ok(false) {
                failures.push(format!("quirk {source:?}: {result:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    const RS_FIXTURES_MORE: &[(&str, &str)] = &[
        (
            "types.rs",
            "#![allow(dead_code)]\nuse {::std::io, crate::model::{self, *}};\n#[::tool::stable(1.59)]\ntype Callback = unsafe extern \"C\" fn(data: *mut Data, _: usize,) -> ::std::ffi::c_int;\ntype Hook = for<'a> fn(&'a u8);\ntype Handler = Box<dyn for<'a> Fn(&'a Data) -> Token![+] + Send>;\npub struct Wrapper<#[doc = \"x\"] T: ::core::hash::Hasher, const N: usize = DEFAULT_N>(#[from] pub T, [u8; N]);\npub struct Config<const C: Encoded = { Encoded::DEFAULT.encode() }>;\nenum Source { Io(#[from] io::Error), Raw(core::primitive::u8) }\ntrait Text where for<'s> &'s Self: Reader { type List<'a, T: 'a>: Reader where Self: 'a; }\nimpl !Send for Wrapper<u8> {}\nfn split<K, V>(list: &[Bucket<K, V>]) -> impl Fn(&usize) -> u64 + use<'_, K, V> where K: AsRef<[V]> + for<'a> Extend<&'a V>, V: Sized<ArrayType<K> = [K; 2]> { list.go() }\nfn shape(at: crate::model::Shape::Circle, other: <Self as Core>::Kind::Part) -> <[u8; 4] as Into<u8>>::Out;\n",
        ),
        (
            "paths.rs",
            "fn go(text: &str, data: Data) -> Option<()> {\n    let first = <&[u8]>::try_from(text)?;\n    let second = <Self as Core>::Kind::make::<u8>(text);\n    let third = <<W as Word>::Blocks>::USIZE;\n    let heap = Heap::<u8> { size: 0 };\n    let near = model::Heap::<u8, Vec<u8>> { size: 0, #[cfg(unix)] data };\n    let far = crate::model::Shape::Circle { 0: data };\n    let options = Options::<Extended> { level: 1, ..Default::default() };\n    ::root_dir(::root_name, None::<Repr>);\n    if data.size as usize <= text.len() && first < 2. { return unsafe { data.go() }; }\n    let old = data.old(r\"a\", br\"b\", union, default, gen);\n    let near = data.each(|x| 0..(x + 1));\n    let all = data.each(#[inline(always)] |_, part| part.go(), 1);\n    [Data::MIN; _];\n    (_, first) = (data, first);\n    let open = data.size()..;\n    for part in 1.. { part.go(); }\n    None\n}\n",
        ),
        (
            "patterns.rs",
            "fn go(data: Data, mut H: [u32; 8]) {\n    let (low, mut high);\n    let [left, right]: [u32; 2];\n    let ref mut input = make(data);\n    let (ok, value) = { unsafe fn inner(dst: *mut u8) -> u8 { dst.read() } inner(data) };\n    let Range { ref start, mut end, ref mut step } = data.range();\n    if let Some(&mut ref p) = data.pred { p.go(); }\n    'outer: for item in data.items() { item.go(); }\n    for mut item in items { item.go(); }\n    for ref item in data.items() { item.go(); }\n    match data.kind() {\n        ::model::Kind::A(Kind::B | Kind::C) => { data.a() }\n        &[b'-' | b'+', ref rest @ ..] => rest.go(),\n        -1 => {}\n        [one, two] if let Some(three) = one.go() => three.go(),\n        ref all @ Kind::D(..) | ref all @ Kind::E(_) => all.go(),\n        8.. => 1,\n        ..=5 | 0...7 => break if let Some(four) = data.four() { four.go() } else { 2 },\n        _ => {}\n    }\n    data.map(|mut part: Vec<u8>| part.len());\n    let number = if data.ok() { data.a() } else { data.b() } as u16;\n    let ready = if data.ok() { data.a() } else { data.b() }.done();\n}\n",
        ),
        (
            "statements.rs",
            "#![doc = include_str!(\"../README.md\")]\n#![doc = env!(\"CARGO_PKG_VERSION\")]\n::windows_targets::link!(\"a\" fn go());\ncrate::select! { a => b }\nmacro_rules! call ( ($a:expr) => { $a.go() }; );\nconst F: f64 = 1. * PI;\nmacro_rules! number { ($name:ident) => {\n    #[cfg(unix)]\n    fn $name<V>(self, v: V) where V: a::Visitor {}\n    #[cfg(windows)]\n    fn $name<V>(self, v: V) where V: Visitor {}\n}; }\nnumber!(read_i8);\nfn union(self_: Data) -> u8 {\n    vec! { 1 }\n    let union = make();\n    ;\n    match union.go() { 1 => {} _ => {} }\n    &mut union.values\n}\nfn spawn(data: Data) {\n    tokio::spawn(async move { data.go().await });\n    let run = || -> Vec<u8> { data.run() };\n    let enc = match data { A => first, _ => second }(1, 2);\n    let line = &data.bytes()[..=1];\n    let path = &data.path[..data                                                            .path.iter().position(|b| *b == 0).ok_or(1)?];\n    let place = (&raw mut data.blocks[0]).cast::<i32>();\n    let long = data // the first\n        .prepare_everything_before_the_first_step() // the second\n        .and_then_continue_with_the_second_step().finish();\n}\n",
        ),
        (
            "branches.rs",
            "fn go(a: &A, b: bool) {\n    let one = match a.x() { Ok(v) => v, Err(_) => return (1, 2) };\n    let two = if b { return } else if let Some(w) = a.y() { w.z().q } else { (*a).w()? };\n    let three = match a { None => a.b(), mut v if v.c() => { v.d() } FIRST => 1 };\n    let four = &(a.x()[1..]);\n    let five = match b { true => Some(a), _ => crate::make(a) };\n    let (six, _) = match a.x() { A::B(v) | A::C(v) => v.d(), _ => Self::LAST };\n    let seven = a.map(|x| x.y(1).z).and_then(A::parse).map_or(1, |x| { x }).filter_map(|&x| a.b(x)?.c());\n    a.a_long_name_for_the_first_step(b).another_long_name_for_the_second_step(1).map(|x| x.y()).unwrap().then_this();\n    match a.x() { ref v => v.a(), 1 => 2, v => { v.b() } };\n    match a.x() { _ if b => 1, v if b => v.c(), ref v if b => v.d(), _ => 2 };\n}\n",
        ),
        (
            "tuples.rs",
            "fn take(a: A, b: B) {\n    let (Some(x), y, _) = (&mut a.x, b.y()?, 1) else { return };\n    let (one, (two, three)) = (a, (b.f::<u8, V>(), /* c */ &a.z));\n    if let (Some(four), Ok(five)) = (a.g(), b.h(1, 2)) { four.x(five); }\n    match (a, b.k) { (p, q) => p.x(q), (Some(r), _) if r.z() => 1 };\n    let (six, seven) = (a.x)(b, a);\n    let (eight,) = (a.f(),);\n    let (nine, ten) = (if a { b } else { a }, [a, b]);\n    let (cut, tail): (&A, &B) = (&a.x, &b.y);\n}\n",
        ),
        (
            "operators.rs",
            "impl V {\n    fn operate(&self, a: V, mut b: V, m: M) -> V {\n        let c = &a + &b - a;\n        b += a * 2;\n        b |= Self::K.x();\n        self.v <<= b >> a;\n        m[&1].x(m[0] ^ 1.0);\n        m[..2] = a.f()?[1];\n        let d = a.f() % b as u8 & c || a == b && a < b;\n        let e = &mut a.x / &&b + -a * !b - (a) - x!(a + b);\n        a.x().y\n            // why\n            + b;\n        self + a[b][c] - a.0 + 3\n    }\n}\n",
        ),
        (
            "bounds.rs",
            "struct A<T: x::Extra + Plain, U> where U: Bound<u8>, T: Copy { t: T, u: U }\nstruct B<T>(T) where T: Extra;\nunion C<T: Copy> { t: T }\nenum D<T: Extra> where T: Plain { E(T) }\ntrait F<T: Extra>: Base where T: Plain { fn f(&self, t: T) { t.g(); } }\ntype G<T: Extra> = B<T>;\nfn go(r: R) {\n    let one = r.get::<Level>().cloned().unwrap();\n    let two = r.names().collect::<Vec< x::Item >>();\n    r.pick::<A, B>().get::<&'static str>().f();\n    r.map::<Level, _>(A::b).g();\n}\n",
        ),
        (
            "x.rs",
            "fn values() {
    let one = unsafe { Clock::read() };
    let chain = unsafe { source.open()?.read() };
    let several = unsafe { prepare(); Clock::read() };
    let ended = unsafe { Clock::read(); };
    let commented = unsafe { /* safe */ Clock::read() };
    let plain = unsafe { value };
    let empty = unsafe {};
    let typed: Clock = unsafe { Clock::read() };
    let (left, right) = unsafe { pair() };
    let after = unsafe { Clock::read() }.tick();
    let a = Options { level: 3, ..Default::default() };
    let b = crate::config::Options { ..Default::default() };
    let c = Self { level: other(), .. Default :: default() };
    let d = Options { ..Options::default() };
    let e = Options { ..Default::default().quiet() };
    let f = Options { ..make(Default::default()) };
    let g = Outer { inner: Inner { ..Default::default() }, ..Default::default() };
    let h = ::config::Options { ..Default::default() };
    let i = Holder { decode: Some(inner::<D>), other: other::<D> };
    let j = outer::<D>;
    let k = outer::<D>()?.next::<D>(Wrap::<u8>, make::<D>);
    run(m::deep::<D>, (each::<D>, 1), &whole::<D>);
}
#[unsafe(no_mangle)]
extern \"C\" fn exported_symbol() {}
",
        ),
        (
            "src/associated.rs",
            "pub trait Sink {
    type Error: std::fmt::Debug;
    type View<'a>: Clone where Self: 'a;
    fn end(&self) -> Result<(), Self::Error>;
}
extern \"C\" { type Opaque; fn close(handle: *mut Opaque); }
impl Sink for Core {
    type Error = u8;
    fn end(&self) -> Result<(), Self::Error> {
        enum Phase { Start, Stop(u8) }
        struct Inner;
        impl Inner { fn deep() { fn deeper() {} } }
        fn helper() {}
        const LIMIT: u8 = 1;
        Ok(())
    }
}
fn run<S: Sink>(sink: S) -> <S as Sink>::Error { todo!(sink, Phase) }
macro_rules! assert_impl { ($ty:ident is $marker:ident) => { fn $ty() { need::<$ty, dyn $marker>(); } }; }
assert_impl!(Delimiter is Send);
fn list() { check!(vec![Any, Many], x as Kind, LIMIT, const FIRST: u8 = 1, a.Upper); }
",
        ),
        (
            "x.rs",
            "macro_rules! getters {
    ($( $(#[$meta:meta])* $get:ident / $get_mut:ident : $variant:ident => ($ret:ty, $mut_ty:ty) = $text:literal, ($($pat:tt)*); )+) => {
        $(
            $(#[$meta])*
            pub fn $get(&self) -> Result<$ret, Error> { fail($text) }
            pub(crate) fn $get_mut(&mut self) -> Result<$mut_ty, Error> { fail($text) }
        )+
    };
}
macro_rules! cases {
    ($($name:ident: $value:expr,)*) => { $( #[test] fn $name() { check($value); } )* };
}
macro_rules! make {
    ($vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out:ty $body:block) => {
        $vis fn $name($($arg: $ty),*) -> $out $body
    };
    ($name:ident) => { fn $name() {} };
}
macro_rules! twice { ($n:ident) => { fn $n() {} }; }
macro_rules! twice { ($n:ident, $m:ident) => { fn $m() {} }; }
impl Object {
    getters! {
        #[inline] as_name / as_name_mut: Name => (&[u8], &mut Vec<u8>) = \"Name\", (value);
        as_map / as_map_mut: Map => (&HashMap<K, V>, &mut HashMap<K, V>) = \"Map\", (value, _);
    }
}
cases! { first: a == b, second: |x, y| x + y, third: f::<A, B>(1), }
make!(pub(crate) sum(a: u8, b: Vec<u8>) -> u8 { a });
make! { plain }
make!(1 + 1);
twice!(neither);
mod inner { cases! { nested: 1, } }
fn body() { make!(local); }
",
        ),
        (
            "x.rs",
            "use crate::error::Result;
use crate::color::Color::*;
impl<T: Sink + ?Sized> Sink for Box<T> { type Out = T; fn put(&self) { (**self).put() } }
impl Sink for std::sync::Arc<Plain> { fn put(&self) {} }
pub struct Holder { sink: Box<dyn Sink>, plain: Box<Plain> }
pub fn load() -> Result<u8> { Ok(LIMIT) }
pub fn std() -> std::result::Result<u8, ()> { Ok(-LIMIT + STEP * 2) }
pub fn pairs(n: usize) -> bool {
    let values = (space, digit, Unit);
    let list = [first, second, LAST];
    let same = [LAST; COUNT];
    let (LOW, ref High, mut Wide) = values;
    match n { MIN..=MAX => LIMIT, LOW => n, x @ TOP => x, Some(NONE) | Pair(A, B) => n, _ => n };
    if let Red | Green(Inner) = color {}
    for Item in LIST {}
    let f = |Arg: u8| Arg > LIMIT;
    Color::make::<Kind>(LIMIT)(MORE).field[INDEX] == (LIMIT) && !FLAG
}
macro_rules! each {
    ($($T:ident),*) => { $(impl Sink for $T {} const X: u8 = LIMIT;)* };
}
",
        ),
        (
            "x.rs",
            "pub fn pick(flag: bool, items: &[i32]) -> i32 {
    let chosen = if flag { 1 } else { 2 };
    let total = match items.len() {
        0 => 0,
        n => n + chosen,
    };
    let mut pending = vec![chosen];
    while let Some(item) = pending.pop() {
        if item > total {
            return item;
        }
    }
    total
}
",
        ),
        (
            "x.rs",
            "pub async fn fetch(url: &str) -> Result<String, std::io::Error> {\n    let client = reqwest::Client::new();\n    client.get(url).await?.text().await\n}\n\npub unsafe fn raw_ptr(p: *const u8) -> *mut u8 {\n    p as *mut u8\n}\n\npub extern \"C\" fn callback(code: i32) -> i32 {\n    code\n}\n\npub fn apply<F: FnMut(i32) -> i32>(mut f: F, v: i32) -> i32 {\n    let inc = |x: i32| x + 1;\n    f(inc(v))\n}\n",
        ),
        (
            "x.rs",
            "pub mod inner {\n    pub fn deep() -> i32 {\n        3\n    }\n\n    pub mod deeper {\n        pub fn deepest() -> i32 {\n            super::deep()\n        }\n    }\n}\n\n#[path = \"legacy.rs\"]\nmod legacy;\n\npub fn call_deep() -> i32 {\n    inner::deep() + inner::deeper::deepest()\n}\n",
        ),
        (
            "x.rs",
            "pub struct Wrap<T>(T);\n\nimpl<T: Clone, U> Wrap<T> {\n    pub fn value(&self) -> T {\n        self.0.clone()\n    }\n\n    pub fn other(&self) -> Option<T> {\n        Some(self.0.clone())\n    }\n}\n",
        ),
        (
            "x.rs",
            "pub fn r#type(data: Box<dyn Iterator<Item = u8> + Send>) -> impl Iterator<Item = u8> {\n    data\n}\n\npub struct Factory;\n\nimpl Factory {\n    pub fn make() -> Self {\n        Factory\n    }\n\n    pub fn name(&self) -> &'static str {\n        \"factory\"\n    }\n}\n",
        ),
        (
            "x.rs",
            "pub trait Repository {\n    type Key: Clone;\n    const NAME: &'static str;\n    fn find(&self, key: Self::Key) -> Option<Self>;\n}\n\npub struct MemoryRepo {\n    pub keys: Vec<String>,\n}\n\nimpl Repository for MemoryRepo {\n    type Key = String;\n    const NAME: &'static str = \"memory\";\n\n    fn find(&self, key: Self::Key) -> Option<Self> {\n        None\n    }\n}\n",
        ),
        (
            "x.rs",
            "pub fn side_effects() {\n    #[allow(unused_variables)]\n    let ready = compute_ready();\n    ready;\n}\n\nfn compute_ready() -> bool {\n    true\n}\n",
        ),
        (
            "x.rs",
            "#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn it_works() {\n        assert!(super::compute_ready());\n    }\n}\n\npub(super) fn hidden() {}\n\npub(crate) struct Internal {\n    pub(super) field: i32,\n}\n",
        ),
        (
            "x.rs",
            "pub fn qualified<T>(value: T) -> T\nwhere\n    <T as std::fmt::Display>::Err: Clone,\n{\n    value\n}\n\npub fn typed_lets(items: Vec<String>) -> Vec<String> {\n    let owned: Vec<String> = items.clone();\n    let slice: &[String] = &owned;\n    let first = slice[0].clone();\n    let made = String::from(first);\n    let tried = make_thing().unwrap();\n    let chained = make_thing()?;\n    let plain = fallback;\n    owned\n}\n\nfn make_thing() -> Result<String, String> {\n    Ok(String::new())\n}\n",
        ),
        (
            "x.rs",
            "pub fn hosted() {\n    let result = ::std::panic::catch_unwind(|| {});\n    result\n}\n",
        ),
        (
            "x.rs",
            "/// Detached doc sentence.\n/// Second line follows.\n\n#[test]\nfn detached() {}\n",
        ),
        (
            "x.rs",
            "pub struct Pair(pub Item, Option<Vec<Item>>);\n\npub fn patterns(b: &Builder, pairs: &[(u8, Item)], opt: Option<Item>) {\n    for (_, item) in pairs.iter() { item.hit(); }\n    for mut item in b.items()[1..].iter().skip(1) { item.hit(); }\n    for &(ref a, b) in pairs { a.x(); b.hit(); }\n    let (left, .., right) = b.three()?;\n    let [first, rest @ ..] = b.slice() else { return };\n    if let Some(item) = b.maybe() && let Ok((x, _)) = b.parts() { item.hit(); x.y(); }\n    while let Some(Some(ref mut node)) = b.stack[0].pop() { node.hit(); }\n    let Some(item) = &mut b.inner.opt else { return };\n    match b.next().await? { Some(item) | Ok(item) => item.hit(), Ok(item) if item.ok() => {}, Other(Some(y)) => y.hit(), z => z.hit() }\n    pairs.iter().map(|(index, item)| item.hit()).for_each(move |x| drop(x));\n    pairs.iter().fold::<u8, _>(0, |sum, &(_, ref item)| sum + item.hit());\n    opt.map_or_else(|| 0, |Wrapper { item, edge: renamed, .. }| renamed.hit());\n    call(|x, y: &Item| x.hit());\n    let none = None::<String>; let copy = opt; let zero = 0; let me = &b.inner.list[2]; let part = &b.inner.list[..2];\n    let deep = b.a().b().c().d().e().f().g().h().i().j().k().l().m().n().o().p().q();\n}\n\nsuite!(named, |dir: Dir, mut cmd: &mut Command, map: HashMap<Vec<u8>, (A, B)>| {\n    cmd.arg(\"x\"); dir.path().join(map.len()).hit(); self.0.hit(); a.b.c.hit(); x[0].hit(); x[1..2].y().hit();\n    vec![1].hit(); (a + b).hit(); crate::a::make(1)?.await?.hit(); 0..x.hit(); a || b: C; let f = |q: fn(u8) -> Item| q.hit();\n    match x { A | b: T => 1 } ; f(x, b: U | c); $m.hit(); $m.x.hit(); r#type.hit(); Self::make().hit(); self.hit(); x.f::<T>().hit();\n});\n",
        ),
        (
            "x.rs",
            "pub fn macro_paths(x: &Env) -> bool {
    let spaced_a = matches!(x, Env::A | Env::B);
    let direct = vec![Env::A, Env::B];
    let _ = m!(Env :: A);
    let _ = m!(Env:: A);
    let _ = m!(Env ::A);
    let _ = m!(None::<&str>);
    let _ = m!(pack::Finder::<u8>::new());
    spaced_a && direct.is_empty()
}
",
        ),
        (
            "x.rs",
            "struct F;\n\nimpl F {\n    // Section plain one.\n    // Section plain two.\n\n    #[inline(always)]\n    fn find_small(&self) {}\n}\n",
        ),
        (
            "x.rs",
            "rgtest!(named, |dir: Dir, mut cmd: Vec<TestCommand>, at: &pack::Finder, f: fn(x: Item, (A, u8)) -> Self| {
    cmd.run(Mode::Fast { deep: true }); let x = Config { ..Config::default() }; g(Map::<Key, u8>::new());
    struct Local { a: Item } impl Local { } impl Show for Local { } enum Kind { A } union Raw { a: u8 } trait T { } mod M { }
    f::<Item>(); X { }; Outer::Inner { a: 1 }; lower { }; lower::default(); Self { }; Self::default();
});

macro_rules! build { ($Name:ident) => { $Name { a: Item { } }; $Name::default(); Item::default() }; }

pub fn heads(shape: Shape) -> Result<S::Error, io::Error> {
    if let Shape::Ident { byte, .. } = shape { return Ok(Shape::Call { byte }); }
    let _: Vec<M::Captures> = pack::Shape::Other { };
    match shape { Shape::Other { .. } | default::X { .. } => {} Self::Item { .. } => {} }
    match shape { pack::Shape::Unit | self::pack::Shape::Pair(_, true) => {} _ => <Item as Show>::show }
}

#[suite::case]
#[path = \"deep/other.rs\"] pub(crate) mod other;

impl<'a, S: Show + ?Sized> Show for &'a S {
    #[inline]
    fn show(#[cfg(unix)] item: Item, _: fn(_) -> u8) -> Flag<true> { for part in self { part.0(); } }
}

trait Paint { fn paint(brush: Brush) -> u8; fn fill(brush: Brush) { brush.dip(); } }
extern \"C\" { fn poke(brush: *const Brush); }

////////////////////
/// Runs over lines.
fn after_separator<I: Iterator<Item: Show>>(items: I) -> ::pack::Shape { drop(items) }

fn pick(kind: u8) -> fn(&str) -> u8 {
    match kind { 0 => zero, 1 => (one), 2 => &two, 3 => { three } 4 => four::<u8>, 5 => self, 6 => true, _ => crate::rest }
}
",
        ),
    ];

    #[test]
    fn differential_oracle_rust_fixtures_more() {
        let mut failures = Vec::new();
        for (index, (path, source)) in RS_FIXTURES_MORE.iter().enumerate() {
            let result = check_rs(path, source.as_bytes());
            if result != Ok(true) {
                failures.push(format!("fixture {index} ({path}): {result:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn rust_macro_binding_holds_only_for_the_inserted_code() -> std::io::Result<()> {
        let source = include_str!(
            "../../../tests/fixtures/resolve/rust-macros-and-bounds/src/bound_macro.rs"
        );
        assert_eq!(check_rs("bound_macro.rs", source.as_bytes()), Ok(true));
        let parsed = engine_parsed_rs("bound_macro.rs", source.as_bytes());
        for (line, name, value, start, end) in [
            (34, "this", "self,take()", "{\n            this.item", ");"),
            (41, "row", "input,take()", "row.item.visit", ")\n    }"),
        ] {
            let binding = parsed
                .facts
                .bindings
                .iter()
                .find(|binding| binding.name == name && binding.line == line)
                .ok_or_else(|| std::io::Error::other(format!("missing binding for {name}")))?;
            assert_eq!(
                binding
                    .type_name
                    .strip_prefix(crate::domain::facts::CHAIN_QUALIFIER_PREFIX),
                Some(value)
            );
            let bounds = binding
                .visibility
                .as_ref()
                .ok_or_else(|| std::io::Error::other("missing visibility"))?;
            assert!(source[bounds.start as usize..].starts_with(start));
            assert!(source[bounds.end as usize..].starts_with(end));
            assert!(!binding.declared);
        }

        let call = "mapped!(input, mut row => row.item.visit())";
        let base = "macro_rules! mapped { ($x:ident, $y:pat_param => $e:expr) => {{ let $y = $x.take(); $e }}; }";
        for (rule, invocation) in [
            (base.to_owned(), call.trim_end_matches(')')),
            (base.replace("$e }}", "0 }}"), call),
            (base.replace("$e }}", "stringify!($e) }}"), call),
            (base.replace("$e }}", "$e; let $y = other(); $e }}"), call),
            (base.replace("$e }}", "let $y = other(); $e }}"), call),
            (format!("{base}\n{base}"), call),
            (
                base.to_owned(),
                "mapped!(input, (row, _) => row.item.visit())",
            ),
        ] {
            let input = format!("{rule}\nfn go() {{ {invocation} }}");
            let parsed = engine_parsed_rs("cut.rs", input.as_bytes());
            assert!(
                !parsed
                    .facts
                    .bindings
                    .iter()
                    .any(|binding| binding.name == "row"),
                "{input}"
            );
        }
        Ok(())
    }

    /// Explicit expectations: both extraction paths read macro tokens through one function, so
    /// their comparison proves nothing about it.
    #[test]
    fn macro_tokens_name_calls_paths_and_types() {
        let source = r#"
fn entry() {
    check!(size_of::<Entry>(), Map::<Key, u8>::open(1), <Item as Show>::show(&x), <Item>::make());
    check!(store.get(1).name::<u8>(), ..edge(2), $x.lost(), $T::lost(), a::B::C, io::Error::new(3));
    check!(vec![1], self::go(), u8::max(1, 2), if (a) { 1 }, for y in (0..2).chain(z) {}, 'a: Low {});
}
macro_rules! build {
    ($name:ident ( $value:expr ) => $body:block) => {
        fn declared(x: u8) {}
        struct Hidden { a: u8 }
        $crate::wrap!($value);
        $crate::text::Item::from($value);
        $(impl Show for Shape { })*
    };
}
"#;
        let engine = engine_parsed_rs("x.rs", source.as_bytes());
        let found: Vec<String> = engine
            .facts
            .refs
            .iter()
            .filter(|found| found.name.as_str() != "check")
            .map(|found| {
                let qualifier = found.qualifier.as_ref().map_or("", |path| path.as_str());
                format!("{} {:?} {qualifier}|{}", found.line, found.kind, found.name)
            })
            .collect();
        assert_eq!(
            found,
            [
                "3 Type |Entry",
                "3 Type |Item",
                "3 Type |Item",
                "3 Type |Key",
                "3 Type |Map",
                "3 Type |Show",
                "3 Call Item|make",
                "3 Call Map|open",
                "3 Call Show|show",
                "3 Call |size_of",
                "4 Type a|B",
                "4 Value a::B|C",
                "4 Type io|Error",
                "4 Type |a",
                "4 Call |edge",
                "4 Call store|get",
                "4 Type |io",
                "4 Call store.get(1)|name",
                "4 Call io::Error|new",
                "5 Type |Low",
                "5 Call self::|go",
                "5 Call u8|max",
                "11 Call |wrap",
                "12 Type crate::text|Item",
                "12 Call crate::text::Item|from",
                "13 Type |Shape",
            ]
        );
        assert_eq!(check_rs("x.rs", source.as_bytes()), Ok(true));
    }

    #[test]
    fn rust_product_sources_match_the_engine() -> std::io::Result<()> {
        // Real enum paths, lifetime bounds, nested matches and macro arguments.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for path in [
            "src/domain/facts.rs",
            "src/domain/name.rs",
            "src/app/query/find.rs",
            "src/infra/store/codec.rs",
            "src/infra/walk.rs",
            "src/resolve/rust_values.rs",
        ] {
            let source = std::fs::read(root.join(path))?;
            assert_eq!(check_rs(path, &source), Ok(true), "{path}");
        }
        Ok(())
    }

    fn corpus_rs_files() -> Vec<std::path::PathBuf> {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name() != ".git" && entry.file_name() != "target" {
                        walk(&path, out);
                    }
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        if let Ok(home) = std::env::var("HOME") {
            let registry = std::path::Path::new(&home).join(".cargo/registry/src");
            if let Ok(entries) = std::fs::read_dir(&registry) {
                for entry in entries.flatten() {
                    let base = entry.path();
                    let Ok(crates) = std::fs::read_dir(&base) else {
                        continue;
                    };
                    for entry in crates.flatten() {
                        walk(&entry.path(), &mut files);
                    }
                }
            }
        }
        files.sort();
        files.dedup();
        files
    }

    #[test]
    #[ignore = "needs READER_PROBE_ROOT"]
    fn probe_projects() {
        super::support::probe("rs", check_rs);
    }

    #[test]
    #[ignore = "corpus differential oracle"]
    fn differential_oracle_rust_corpus() {
        let files = corpus_rs_files();
        assert!(!files.is_empty(), "Rust corpus is missing");
        let (mut identical, mut bailed, mut differing) = (0usize, 0usize, 0usize);
        // Valid Rust that only the grammar rejects.
        let mut rejected = 0usize;
        let mut reports = Vec::new();
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            match check_rs(&name, &source) {
                Ok(true) => identical += 1,
                Ok(false) => {
                    bailed += 1;
                    eprintln!("left to the grammar: {name}");
                }
                Err(diff) if diff.ends_with("coverage: fast Complete != engine ParseErrors") => {
                    rejected += 1;
                    eprintln!("rejected by the grammar: {name}");
                }
                Err(diff) => {
                    differing += 1;
                    if reports.len() < 20 {
                        reports.push(diff);
                    }
                }
            }
        }
        eprintln!(
            "rust corpus: {identical} identical, {bailed} bailed, {rejected} rejected by the grammar, {differing} differing of {} files",
            files.len()
        );
        assert_eq!(differing, 0, "{}", reports.join("\n"));
    }

    #[test]
    #[ignore = "mutation differential oracle"]
    fn differential_oracle_rust_mutations() {
        let mut failures = Vec::new();
        let (mut identical, mut bailed) = (0usize, 0usize);
        let all = RS_FIXTURES.iter().chain(RS_FIXTURES_MORE);
        for (index, (path, source)) in all.enumerate() {
            super::support::fixture_mutations(source.as_bytes(), |variant| {
                match check_rs(path, variant) {
                    Ok(true) => identical += 1,
                    Ok(false) => bailed += 1,
                    Err(diff) => failures.push(format!(
                        "fixture {index}: {diff} in {:?}",
                        String::from_utf8_lossy(variant)
                    )),
                }
                failures.len() < 20
            });
            if failures.len() >= 20 {
                break;
            }
        }
        eprintln!(
            "rust mutations checked: {identical} identical, {bailed} bailed, {} differing",
            failures.len()
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Paired single-thread extraction throughput on the Rust corpora (accepted files only).
    #[test]
    #[ignore = "throughput measurement"]
    fn rust_throughput_paired() {
        let files = corpus_rs_files();
        let mut sources: Vec<(String, Vec<u8>)> = Vec::new();
        let mut total = 0usize;
        let (pack, _, _) =
            super::super::lang::lookup_for_source(FileType::Rust, "x.rs", None).expect("Rust pack");
        for path in &files {
            if let Ok(source) = std::fs::read(path) {
                let name = path.to_string_lossy().into_owned();
                if super::rust::extract(&name, &source, false, false, &pack.hooks).is_some() {
                    total += source.len();
                    sources.push((name, source));
                }
            }
        }
        eprintln!(
            "rust throughput: {} accepted of {} files",
            sources.len(),
            files.len()
        );
        let run = |fast: bool| -> f64 {
            let start = std::time::Instant::now();
            for (path, source) in &sources {
                if fast {
                    std::hint::black_box(super::rust::extract(
                        path,
                        source,
                        false,
                        false,
                        &pack.hooks,
                    ));
                } else {
                    std::hint::black_box(engine_parsed_rs(path, source));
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
        eprintln!("rust throughput: {mb:.2} MB");
        eprintln!("fast  : {fast_best:.3}s ({:.1} MB/s)", mb / fast_best);
        eprintln!("engine: {engine_best:.3}s ({:.1} MB/s)", mb / engine_best);
        eprintln!("ratio : {:.1}x", engine_best / fast_best);
    }
}

#[cfg(all(test, feature = "lang-java"))]
mod encoding_tests {
    use crate::domain::filetype::FileType;

    /// A comment in Latin-1 costs no fact and moves no place.
    #[test]
    fn other_encodings_are_read() -> Result<(), String> {
        let source =
            b"/* Gr\xfc\xdfe */\nclass Row {\n  String open() { return load(\"\xe4\"); }\n}\n";
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Java, "Row.java", Some(source))
                .ok_or("no pack")?;
        let parsed = super::read(FileType::Java, "Row.java", source, false, true, &pack.hooks)
            .ok_or("given up")?;
        let names: Vec<(&str, u32)> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| (symbol.name.as_str(), symbol.line))
            .collect();
        let call = source.windows(4).position(|word| word == b"load");
        let found = parsed.facts.refs.iter().find(|call| call.name == "load");
        if names != [("Row", 2), ("open", 3)] || found.map(|found| found.byte as usize) != call {
            return Err(format!("{names:?} {found:?}"));
        }
        Ok(())
    }
}
