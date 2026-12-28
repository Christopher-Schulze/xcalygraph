//! Tests of the extraction that read thousands of damaged texts say the same as long as the code and
//! the texts are the same. A passed one leaves a proof under a hash of both and is not computed again,
//! like a compiled unit. CI and the check before a release set `SILPHSCOPE_PROVE_ALL` and compute
//! every one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

/// What the extraction is made of, and the texts that tests read.
const SOURCES: &[&str] = &[
    "src/extract",
    "src/domain",
    "tests/fixtures",
    "vendor",
    "build.rs",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
];

/// A path in the repository and what the file holds.
type Source = (String, Vec<u8>);

/// The proof of the running test: a file in `target/proven/`, or nothing where none can be given.
pub(crate) struct Proof(Option<PathBuf>);

impl Proof {
    pub(crate) fn of_this_test() -> Self {
        Proof(place())
    }

    /// The test passed before on the same sources.
    pub(crate) fn holds(&self) -> bool {
        self.0.as_deref().is_some_and(Path::is_file)
    }

    /// Notes that the test passed, in place of the proof for older sources.
    pub(crate) fn keep(self) {
        let Some(proof) = self.0 else { return };
        let stored = || -> std::io::Result<()> {
            let folder = proof.parent().unwrap_or(&proof);
            std::fs::create_dir_all(folder)?;
            let name = proof.file_name().unwrap_or_default().to_string_lossy();
            let test = &name[..name.len() - HASH_DIGITS];
            for entry in std::fs::read_dir(folder)? {
                let entry = entry?;
                if entry.file_name().to_string_lossy().starts_with(test) {
                    std::fs::remove_file(entry.path())?;
                }
            }
            std::fs::write(&proof, "")
        };
        if let Err(error) = stored() {
            eprintln!("no proof kept: {error}");
        }
    }
}

const HASH_DIGITS: usize = 16;

fn place() -> Option<PathBuf> {
    if std::env::var_os("SILPHSCOPE_PROVE_ALL").is_some() {
        return None;
    }
    let test = std::thread::current().name()?.to_owned();
    let program = std::env::current_exe().ok()?;
    let sources = sources()?;
    let hash = hash(sources, reader_of(&test))?;
    let folder = program.ancestors().nth(3)?.join("proven");
    let name = test.replace("::", ".");
    Some(folder.join(format!("{name}-{hash:0width$x}", width = HASH_DIGITS)))
}

/// The files with their contents, or `None` when one is younger than this program, which then proves
/// nothing about it.
fn sources() -> Option<&'static [Source]> {
    static SOURCE_FILES: OnceLock<Option<Vec<Source>>> = OnceLock::new();
    SOURCE_FILES
        .get_or_init(|| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"));
            let changed = |path: &Path| std::fs::metadata(path).ok()?.modified().ok();
            let built: SystemTime = changed(&std::env::current_exe().ok()?)?;
            let mut open: Vec<PathBuf> = SOURCES.iter().map(|path| root.join(path)).collect();
            let mut files = Vec::new();
            while let Some(path) = open.pop() {
                if path.is_dir() {
                    for entry in std::fs::read_dir(&path).ok()? {
                        open.push(entry.ok()?.path());
                    }
                } else if changed(&path)? > built {
                    return None;
                } else {
                    let name = path.strip_prefix(root).ok()?.to_string_lossy().into_owned();
                    files.push((name, std::fs::read(&path).ok()?));
                }
            }
            files.sort();
            Some(files)
        })
        .as_deref()
}

/// The language whose reader a test compares with the engine: `ruby` of
/// `extract::fast::ruby::differential_oracle::mutations_never_differ`.
fn reader_of(test: &str) -> Option<&str> {
    let reader = test.strip_prefix("extract::fast::")?.split("::").next()?;
    (reader != "tests").then_some(reader)
}

/// The language that a file serves alone if that one has a reader: the reader itself, a language pack
/// or a query. `lang/beam.rs` serves Erlang and Elixir, so it belongs to none.
fn language_of(path: &str) -> Option<&str> {
    let inside = path.strip_prefix("src/extract/")?;
    let (folder, file) = inside.split_once('/')?;
    let first = file.split(['/', '.']).next()?;
    let language = first.split('_').next()?;
    let shared = matches!(language, "mod" | "lexer" | "tree" | "flat");
    (matches!(folder, "fast" | "lang" | "queries") && !shared).then_some(language)
}

/// Hashes everything, for the test of one reader without what serves other languages alone. A
/// language that its files name counts as its own: Groovy reads with parts of Java.
fn hash(sources: &[Source], reader: Option<&str>) -> Option<u64> {
    let readers: Vec<&str> = sources
        .iter()
        .filter_map(|(path, _)| path.strip_prefix("src/extract/fast/")?.strip_suffix(".rs"))
        .collect();
    let language_of = |path| language_of(path).filter(|language| readers.contains(language));
    let mut hash = xxhash_rust::xxh3::Xxh3::new();
    let named: Vec<&[u8]> = sources
        .iter()
        .filter(|(path, _)| reader.is_some() && language_of(path) == reader)
        .map(|(_, source)| source.as_slice())
        .collect();
    if reader.is_some() && named.is_empty() {
        return None;
    }
    for (path, source) in sources {
        let foreign = reader.is_some()
            && language_of(path).is_some_and(|language| {
                Some(language) != reader
                    && !named
                        .iter()
                        .any(|text| memchr::memmem::find(text, language.as_bytes()).is_some())
            });
        if foreign {
            continue;
        }
        hash.update(path.as_bytes());
        hash.update(&(source.len() as u64).to_le_bytes());
        hash.update(source);
    }
    Some(hash.digest())
}

#[cfg(test)]
mod tests {
    use super::{Source, hash, language_of, reader_of};

    fn files(changed: &str) -> Vec<Source> {
        [
            ("src/domain/facts.rs", "facts"),
            ("src/extract/engine.rs", "engine"),
            ("src/extract/fast/groovy.rs", "reads like java"),
            ("src/extract/fast/java.rs", "java"),
            ("src/extract/fast/lexer.rs", "lexer"),
            ("src/extract/fast/ruby.rs", "reader"),
            ("src/extract/fast/ruby_tokens.rs", "tokens"),
            ("src/extract/lang/beam.rs", "packs"),
            ("src/extract/queries/ruby.scm", "query"),
        ]
        .map(|(path, source)| {
            let edit = if path == changed { "!" } else { "" };
            (path.to_owned(), format!("{source}{edit}").into_bytes())
        })
        .into()
    }

    /// A proof ends with a change of anything the test can read, and of nothing else.
    #[test]
    fn a_proof_follows_its_own_sources() {
        assert_eq!(
            reader_of("extract::fast::ruby::differential_oracle::mutations_never_differ"),
            Some("ruby")
        );
        assert_eq!(reader_of("extract::fast::tests::any"), None);
        assert_eq!(language_of("src/extract/fast/c/objc.rs"), Some("c"));
        assert_eq!(language_of("src/extract/ruby_values.rs"), None);
        for (test, changed, ends) in [
            (Some("ruby"), "src/extract/fast/ruby_tokens.rs", true),
            (Some("ruby"), "src/extract/queries/ruby.scm", true),
            (Some("ruby"), "src/extract/fast/lexer.rs", true),
            (Some("ruby"), "src/domain/facts.rs", true),
            (Some("ruby"), "src/extract/lang/beam.rs", true),
            (Some("ruby"), "src/extract/fast/java.rs", false),
            (Some("groovy"), "src/extract/fast/java.rs", true),
            (None, "src/extract/fast/java.rs", true),
        ] {
            let same = hash(&files(""), test) == hash(&files(changed), test);
            assert_eq!(same, !ends, "{test:?} {changed}");
        }
        assert_eq!(hash(&files(""), Some("unknown")), None);
    }
}
