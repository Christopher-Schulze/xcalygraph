//! A natural-language question can name distinct operations in the same file.

use crate::support;

use std::error::Error;
use std::fs;
use std::io;
use std::path::PathBuf;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> io::Result<Self> {
        support::exclusive_dir("search-diversity").map(Self)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn different_query_evidence_in_one_file_survives_duplicate_siblings() -> Result<(), Box<dyn Error>>
{
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    let mut source = String::new();
    for name in ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"] {
        source.push_str(&format!(
            "pub fn compress_archive_{name}() {{\n    let _ = \"compress archive\";\n}}\n\n"
        ));
    }
    source.push_str("pub fn decompress_archive() {\n    let _ = \"decompress archive\";\n}\n");
    fs::write(root.join("archive.rs"), source)?;
    for number in 0..12 {
        fs::write(
            root.join(format!("other_{number}.rs")),
            "pub fn decompress_related() {\n    let _ = \"decompress\";\n}\n",
        )?;
    }
    {
        let verb = "find";
        for json in [false, true] {
            let mut command = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0);
            command
                .args([verb, "compress and decompress archive", "-b", "600", "-C"])
                .arg(&root)
                .arg("--index-dir")
                .arg(work.0.join("index"))
                .env("HOME", &work.0);
            if json {
                command.arg("--json");
            }
            let output = command.output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(
                answer.contains("compress_archive_alpha"),
                "{verb} json={json}: {answer}"
            );
            assert!(
                answer.contains("decompress_archive"),
                "{verb} json={json}: {answer}"
            );
            assert!(
                answer.contains("decompress_related"),
                "{verb} json={json}: {answer}"
            );
        }
    }
    Ok(())
}

#[test]
fn json_names_hits_whose_full_record_does_not_fit() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    for stem in ["a", &"b".repeat(132), &"c".repeat(131), "d"] {
        fs::write(
            root.join(format!("{stem}.py")),
            "def flatten(data): return data\n",
        )?;
    }
    let run = |budget: usize| -> Result<String, Box<dyn Error>> {
        let out = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
            .args(["find", "exact symbol flatten", "--json", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(work.0.join("index"))
            .arg("-b")
            .arg(budget.to_string())
            .output()?;
        assert!(out.status.success() && out.stdout.len() <= budget * 3);
        Ok(String::from_utf8(out.stdout)?)
    };
    let long = ["b".repeat(132), "c".repeat(131)];
    let named = |stems: &[&str]| {
        let hits: Vec<_> = stems
            .iter()
            .map(|stem| format!("\"{stem}.py:1 flatten\""))
            .collect();
        format!("{{\"t\":\"hits\",\"hits\":[{}]}}\n", hits.join(","))
    };
    let all = run(1200)?;
    let rows: Vec<_> = all.split_inclusive('\n').collect();
    assert_eq!(rows.len(), 3, "{all}");
    assert!(
        rows[0].contains("a.py") && rows[0].contains("\"sig\":"),
        "{all}"
    );
    assert!(
        rows[1].contains(&long[0]) && rows[1].contains("\"sig\":"),
        "{all}"
    );
    assert_eq!(rows[2], named(&[&long[1], "d"]));
    // The writer reserves 26 bytes for the JSON truncation notice. Every name fits before the
    // full second record does.
    let names = named(&[&long[0], &long[1], "d"]);
    let boundary = (rows[0].len() + names.len() + 26).div_ceil(3);
    assert_eq!(run(boundary)?, format!("{}{names}", rows[0]));
    let names = named(&[&long[0], &long[1]]);
    assert_eq!(
        run(boundary - 1)?,
        format!("{}{names}{{\"t\":\"more\",\"n\":1}}\n", rows[0])
    );
    Ok(())
}

#[test]
fn find_groups_later_hits_under_the_file_of_the_excerpt() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("paths.py"),
        "def normalize_path(path):\n    return path.strip()\n\ndef normalize_path_helper(path): return path\n",
    )?;
    let out = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
        .args(["find", "normalize_path", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(work.0.join("index"))
        .output()?;
    let answer = String::from_utf8(out.stdout)?;
    assert!(
        out.status.success() && answer.contains("return path.strip()"),
        "{answer}"
    );
    assert!(answer.contains("  4 def normalize_path_helper"), "{answer}");
    assert_eq!(
        answer.lines().filter(|l| *l == "paths.py").count(),
        1,
        "{answer}"
    );
    Ok(())
}

#[test]
fn find_uses_local_spelling_evidence_for_actions_and_compounds() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("tree.ts"),
        "export class Tree {
  addBranch(child: Tree) { this.children.push(child); }
  #refresh() { return this.read(); }
  #run() { const hooks = this.request.before; return this.#runBeforeRequestHooks(hooks); }
  #runBeforeRequestHooks() { return this.read(); }
  refreshInterval() { return 100; }
}
export function emit_cpp() { return 1; }
export function getVnode() { return 2; }
export function fail() { return 0; }
",
    )?;
    for (query, expected) in [
        ("register a subbranch", "addBranch"),
        ("refresh a tree", "#refresh"),
        ("emit C++", "emit_cpp"),
        ("virtual node", "getVnode"),
        ("report a failure", "fail"),
        ("refreshInterval", "refreshInterval"),
        ("run before request hooks", "#runBeforeRequestHooks"),
        ("#runBeforeRequestHooks", "#runBeforeRequestHooks"),
    ] {
        let out = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
            .args(["find", query, "--json", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(work.0.join("index"))
            .output()?;
        let answer = String::from_utf8(out.stdout)?;
        assert!(
            out.status.success()
                && answer
                    .lines()
                    .find(|line| line.starts_with("{\"t\":\"sym\""))
                    .is_some_and(|s| s.contains(&format!(".{expected}\""))),
            "{query} {answer}"
        );
    }
    Ok(())
}

/// C joins the words of a name without a mark. A word that only holds one of the terms, or that
/// says mostly something else, is no match.
#[test]
fn find_reads_names_whose_words_are_joined() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("gc.c"),
        "static void reallymarkobject(int g) { g++; }
static void objectmarkers(int g) { g++; }
static void remarkable(int g) { g++; }
static void markobjectwhileothersarestillwaiting(int g) { g++; }
void lookup(int g) { g++; }
",
    )?;
    let out = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
        .args(["find", "where does it mark objects", "--json", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(work.0.join("index"))
        .output()?;
    let answer = String::from_utf8(out.stdout)?;
    assert!(answer.contains("reallymarkobject"), "{answer}");
    for other in ["remarkable", "whileothers", "lookup"] {
        assert!(!answer.contains(other), "{other}: {answer}");
    }
    Ok(())
}

#[test]
fn find_shows_the_choice_inside_a_long_callback() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("send.ts"),
        "export async function publishMessage() {
  const account = await load();
  const address = account.address;
  const body = await read();
  const to = address.name;
  const template = account.active
    ? activeTemplate
    : welcomeTemplate;
  const mail = build(to, template, body);
  return send(mail);
}\n",
    )?;
    for json in [true, false] {
        let mut cmd = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0);
        cmd.args(["find", "publishMessage", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(work.0.join("index"));
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output()?;
        let answer = String::from_utf8(out.stdout)?;
        assert!(out.status.success(), "{answer}");
        for branch in ["account.active", "? activeTemplate", ": welcomeTemplate"] {
            assert!(answer.contains(branch), "{answer}");
        }
    }
    Ok(())
}

#[test]
fn find_keeps_complementary_operations_ahead_of_repeated_mentions() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("codec.py"),
        "def pack_message(data): return data\ndef pack_header(data): return data\n",
    )?;
    for n in 0..24 {
        fs::write(
            root.join(format!("client{n}.py")),
            format!(
                "def client_{n}(message, header):\n    return pack_header(message) + pack_message(header)\n"
            ),
        )?;
    }
    for query in [
        "find both packing the message and packing the header",
        "pack_header pack_message",
    ] {
        let out = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
            .args(["find", query, "--json", "-b", "600", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(work.0.join("index"))
            .output()?;
        let answer = String::from_utf8(out.stdout)?;
        assert!(out.status.success(), "{answer}");
        // Full records first, then the names of one `hits` record.
        let (full, names): (Vec<_>, Vec<_>) = answer
            .lines()
            .filter(|line| line.contains("\"t\":\"sym\"") || line.contains("\"t\":\"hits\""))
            .partition(|line| line.contains("\"t\":\"sym\""));
        let names = names.iter().flat_map(|line| line.split("\",\""));
        let first = full
            .iter()
            .copied()
            .chain(names)
            .take(5)
            .collect::<Vec<_>>();
        for name in ["pack_message", "pack_header"] {
            assert!(
                first
                    .iter()
                    .any(|l| l.contains("codec.py") && l.contains(name)),
                "{answer}"
            );
        }
    }
    Ok(())
}

#[test]
fn related_word_forms_find_definitions_without_hiding_exact_matches() -> Result<(), Box<dyn Error>>
{
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("operations.rs"),
        "pub fn validate(ok: bool) -> bool { ok }\n\
         pub fn validation_report(count: usize) -> usize { count }\n\
         pub fn tokenize(text: &str) -> usize { text.split_whitespace().count() }\n\
         pub fn get(items: &[u8]) -> Option<u8> { items.first().copied() }\n",
    )?;
    for (question, expected) in [
        ("validation", "fn validate("),
        ("token", "fn tokenize("),
        ("retrieval", "fn get("),
    ] {
        {
            let verb = "find";
            let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
                .args([verb, question, "-b", "600", "-C"])
                .arg(&root)
                .arg("--index-dir")
                .arg(work.0.join("index"))
                .env("HOME", &work.0)
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(answer.contains(expected), "{verb} {question}: {answer}");
            if verb == "find" && question == "validation" {
                assert!(
                    answer.contains("validation_report")
                        && answer.find("validation_report") < answer.find("fn validate("),
                    "exact match should precede the expansion: {answer}"
                );
            }
        }
    }
    let many_terms = (100..170)
        .map(|number| number.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let long_question = format!("validation {many_terms}");
    {
        let verb = "find";
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
            .args([verb, &long_question, "-b", "600", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(work.0.join("index"))
            .env("HOME", &work.0)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let answer = String::from_utf8(output.stdout)?;
        assert!(answer.contains("validation_report"), "{verb}: {answer}");
    }
    Ok(())
}

#[test]
fn find_is_byte_identical_for_symbols_on_the_same_line() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("operations.rs"),
        "pub fn read_alpha() -> usize { 1 } pub fn read_beta() -> usize { 2 }\n",
    )?;
    for json in [false, true] {
        let mut previous = None;
        for _ in 0..20 {
            let mut command = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0);
            command
                .args(["find", "read", "-b", "600", "-C"])
                .arg(&root)
                .arg("--index-dir")
                .arg(work.0.join("index"))
                .env("HOME", &work.0);
            if json {
                command.arg("--json");
            }
            let output = command.output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(
                answer.contains("read_alpha") && answer.contains("read_beta"),
                "{answer}"
            );
            if let Some(previous) = &previous {
                assert_eq!(previous, &answer, "json={json}");
            }
            previous = Some(answer);
        }
    }
    Ok(())
}

#[test]
fn filtered_symbol_search_keeps_terms_inherited_from_its_file_path() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        root.join("src/alpha.rs"),
        "pub fn load_entry() -> usize { 1 }\npub fn save_entry() -> usize { 2 }\n",
    )?;
    fs::write(
        root.join("src/beta.rs"),
        "pub fn load_entry() -> usize { 3 }\n",
    )?;
    for json in [false, true] {
        let mut command = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0);
        command
            .args([
                "find",
                "alpha entry",
                "-p",
                "src/alpha.rs",
                "-k",
                "fn",
                "-C",
            ])
            .arg(&root)
            .arg("--index-dir")
            .arg(work.0.join("index"))
            .env("HOME", &work.0);
        if json {
            command.arg("--json");
        }
        let output = command.output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let answer = String::from_utf8(output.stdout)?;
        assert!(
            answer.contains("load_entry") && answer.contains("save_entry"),
            "{answer}"
        );
        assert!(!answer.contains("beta.rs"), "{answer}");
    }
    Ok(())
}

#[test]
fn exact_names_keep_their_bonus_for_ascii_and_unicode() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("operations.rs"),
        "pub fn Read_Entry() -> usize { 1 }\n\
         pub fn read_entry_other() -> usize { 2 }\n\
         pub fn Café_report() -> usize { 3 }\n\
         pub fn café_report_other() -> usize { 4 }\n",
    )?;
    for (question, expected) in [("READ-ENTRY", "Read_Entry"), ("CAFÉ_REPORT", "Café_report")] {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
            .args(["find", question, "-b", "600", "--json", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(work.0.join("index"))
            .env("HOME", &work.0)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let answer = String::from_utf8(output.stdout)?;
        let first = answer.lines().next().ok_or("missing search result")?;
        assert!(first.contains(expected), "{question}: {answer}");
        let score: f32 = first
            .split_once("\"score\":")
            .ok_or("missing search score")?
            .1
            .trim_end_matches('}')
            .parse()?;
        assert!(score > 5.0, "exact-name bonus missing: {answer}");
    }
    Ok(())
}

#[test]
fn explicit_exact_symbol_queries_reject_semantic_neighbors_and_keep_behavioral_search()
-> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        root.join("src/lib.rs"),
        "pub mod accounts;\npub mod auth;\npub mod billing;\n",
    )?;
    fs::write(
        root.join("src/accounts.rs"),
        "pub fn validate_request() -> bool { false }\n",
    )?;
    fs::write(
        root.join("src/auth.rs"),
        "pub fn validate_request() -> bool { true }\n",
    )?;
    fs::write(
        root.join("src/billing.rs"),
        "pub struct BillingClient;\n\
         pub fn invoice_billing_client_config() {}\n\
         pub fn payment_billing_client_config() {}\n\
         pub fn authorize_invoice_before_creation() -> bool { true }\n\
         pub fn validate_invoice() {}\n\
         /// Performs billing persistence.\n\
         pub fn persist_billing_client() {}\n",
    )?;
    let index = work.0.join("index");
    let run = |verb: &str, query: &str, json: bool| {
        let mut command = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0);
        command
            .args([verb, query, "-b", "600", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(&index);
        if json {
            command.arg("--json");
        }
        command.output()
    };

    for query in [
        "where is the exact symbol `InvoiceBillingClient` defined?",
        "WHERE IS THE EXACT SYMBOL PaymentBillingClient defined?",
    ] {
        {
            let verb = "find";
            for json in [false, true] {
                let output = run(verb, query, json)?;
                assert_eq!(
                    output.status.code(),
                    Some(4),
                    "{verb} json={json} query={query}: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
                assert!(
                    output.stdout.is_empty(),
                    "{verb} json={json} query={query}: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
        }
    }

    {
        let verb = "find";
        for json in [false, true] {
            let output = run(
                verb,
                "where is the exact symbol `BillingClient` defined",
                json,
            )?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(answer.contains("BillingClient"), "{answer}");
            if verb == "find" {
                assert!(
                    !answer.contains("invoice_billing_client_config"),
                    "{answer}"
                );
                assert!(
                    !answer.contains("payment_billing_client_config"),
                    "{answer}"
                );
            }

            let output = run(
                verb,
                "where is the exact symbol auth::validate_request defined",
                json,
            )?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(answer.contains("src/auth.rs"), "{answer}");
            if verb == "find" {
                assert!(!answer.contains("src/accounts.rs"), "{answer}");
            } else if let Some(accounts) = answer.find("src/accounts.rs") {
                assert!(
                    answer
                        .find("src/auth.rs")
                        .is_some_and(|auth| auth < accounts),
                    "qualified exact seed must precede unrelated context: {answer}"
                );
            }

            let output = run(
                verb,
                "where is the exact symbol validate_request defined",
                json,
            )?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(answer.contains("src/auth.rs"), "{answer}");
            assert!(answer.contains("src/accounts.rs"), "{answer}");

            let output = run(verb, "how is an invoice authorized before creation", json)?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(
                answer.contains("authorize_invoice_before_creation"),
                "{answer}"
            );

            let output = run(
                verb,
                "where are invoice validation and billing persistence implemented",
                json,
            )?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let answer = String::from_utf8(output.stdout)?;
            assert!(answer.contains("validate_invoice"), "{answer}");
            assert!(answer.contains("persist_billing_client"), "{answer}");
        }
    }

    Ok(())
}

#[test]
fn later_find_hits_print_their_name_and_stay_reachable() -> Result<(), Box<dyn std::error::Error>> {
    let root = support::exclusive_dir("find-tiers")?;
    let mut source = String::new();
    for index in 0..8 {
        source.push_str(&format!(
            "pub fn sharedword{index}(first: u32, second: u32) -> u32 {{ first + second }}\n"
        ));
    }
    fs::write(root.join("a.rs"), source)?;
    let run = |args: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
            .args(args)
            .arg("-C")
            .arg(&root)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(String::from_utf8(output.stdout)?)
    };
    let text = run(&["find", "first", "second"])?;
    let symbols: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("  ") && line.contains("sharedword"))
        .collect();
    assert!(symbols.len() >= 4, "{text}");
    assert!(
        symbols
            .iter()
            .take(2)
            .all(|line| line.contains("second: u32")),
        "{text}"
    );
    assert!(
        symbols
            .iter()
            .skip(2)
            .all(|line| !line.contains("second: u32")),
        "{text}"
    );
    let handle = symbols[3].trim().split(' ').next().ok_or("line number")?;
    let shown = run(&["show", &format!("a.rs:{handle}")])?;
    assert!(shown.contains("second: u32"), "{shown}");
    let json = run(&["find", "first", "second", "--json"])?;
    assert_eq!(
        json.matches("second: u32").count(),
        json.matches("\"t\":\"sym\"").count(),
        "{json}"
    );
    assert!(json.contains(&format!("\"a.rs:{handle} ")), "{json}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Names of the hits of `find --json` in rank order.
fn hit_names(work: &TempDir, root: &str, query: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &work.0)
        .args(["find", query, "-b", "600", "--json", "-C"])
        .arg(work.0.join(root))
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout)?;
    let mut names = Vec::new();
    for line in text.lines() {
        if line.starts_with("{\"t\":\"sym\"") {
            let name = line.split("\"name\":\"").nth(1).unwrap_or_default();
            let name = name.split('"').next().unwrap_or_default();
            names.push(name.rsplit('.').next().unwrap_or(name).to_owned());
        } else if let Some(hits) = line.strip_prefix("{\"t\":\"hits\",\"hits\":[") {
            let hits = hits.split('"').filter(|hit| hit.contains(':'));
            names.extend(hits.filter_map(|hit| Some(hit.split_once(' ')?.1.to_owned())));
        }
    }
    Ok(names)
}

#[test]
fn find_recovers_verbs_when_the_regular_noun_stem_is_missing() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("actions.py"),
        "def filter(items): return list(dict.fromkeys(items))\ndef administer(grant): return grant.apply()\ndef orchestrate(plan): return plan.run()\ndef delete(item): return item.remove()\ndef inspect(item): return item.check()\n",
    )?;
    for (noun, verb) in [
        ("filtration", "filter"),
        ("administration", "administer"),
        ("orchestration", "orchestrate"),
        ("deletion", "delete"),
        ("inspection", "inspect"),
    ] {
        let names = hit_names(&work, "root", noun)?;
        assert_eq!(names.first().map(String::as_str), Some(verb));
    }
    Ok(())
}

#[test]
fn find_pairs_a_base_operation_with_its_qualified_variant() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    let mut source = String::from(
        "def print_page(page): return str(page)\ndef print_page_with_line_numbers(page): return list(enumerate(page))\n",
    );
    for n in 0..15 {
        source.push_str(&format!(
            "def preview_{n}(page, line, numbers): return print_page_with_line_numbers(page)\n"
        ));
    }
    fs::write(root.join("printer.py"), source)?;
    for query in [
        "find both plain page printing and page printing with line numbers",
        "find both page printing with line numbers and plain page printing",
    ] {
        let names = hit_names(&work, "root", query)?;
        for expected in ["print_page", "print_page_with_line_numbers"] {
            assert!(names.iter().take(5).any(|s| s == expected), "{names:?}");
        }
    }
    Ok(())
}

#[test]
fn find_pairs_a_callee_with_a_matching_caller() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    let mut source = String::from(
        "def split_records(data): return data.splitlines()\ndef unpack(archive): return split_records(archive.read())\ndef replay(data): return split_records(data)\n",
    );
    for n in 0..15 {
        source.push_str(&format!(
            "def preview_{n}(archive, record, splitter): return splitter(archive, record)\n"
        ));
    }
    fs::write(root.join("reader.py"), source)?;
    let names = hit_names(
        &work,
        "root",
        "find archive decoding and the record splitter it calls",
    )?;
    for expected in ["unpack", "split_records"] {
        assert!(names.iter().take(5).any(|s| s == expected), "{names:?}");
    }
    assert!(!names.iter().take(5).any(|s| s == "replay"), "{names:?}");
    let reversed = hit_names(
        &work,
        "root",
        "find record splitter and the archive decoding it calls",
    )?;
    assert!(
        !reversed.iter().take(5).any(|s| s == "unpack"),
        "{reversed:?}"
    );
    Ok(())
}

#[test]
fn find_pairs_helpers_under_a_shared_caller() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    let mut source = String::from(
        "def locate_folder(path): return path.parent\ndef output_name(path): return path.stem\ndef prepare(path):\n    \"\"\"Folder discovery and output name selection.\"\"\"\n    return locate_folder(path) / output_name(path)\n",
    );
    for n in 0..15 {
        source.push_str(&format!(
            "def folder_discovery_preview_{n}(output, name, folder): return folder / output / name\ndef preview_{n}(a,b,c): return folder_discovery_preview_{n}(a,b,c)\n"
        ));
    }
    fs::write(root.join("paths.py"), source)?;
    let names = hit_names(
        &work,
        "root",
        "find both folder discovery and output name selection",
    )?;
    for expected in ["locate_folder", "output_name"] {
        assert!(names.iter().take(5).any(|s| s == expected), "{names:?}");
    }
    Ok(())
}

#[test]
fn find_keeps_a_producer_of_a_requested_parameter_type() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    let mut source = String::from(
        "pub struct Parcel(pub u32);\nfn assemble(id: u32) -> Parcel { Parcel(id) }\nfn deliver(parcel: Parcel) -> u32 { parcel.0 }\npub fn dispatch(id: u32) -> u32 {\n    let parcel = assemble(id);\n    deliver(parcel)\n}\n",
    );
    for n in 0..15 {
        source.push_str(&format!(
            "pub fn operation_{n}(parcel: Parcel, operation: u32) -> u32 {{ parcel.0 + operation }}\npub fn run_{n}(p: Parcel) -> u32 {{ operation_{n}(p, 1) }}\n"
        ));
    }
    fs::write(root.join("shipping.rs"), source)?;
    let names = hit_names(
        &work,
        "root",
        "where do parcels feed the deliver operation in dispatch",
    )?;
    for expected in ["assemble", "deliver", "dispatch"] {
        assert!(
            names
                .iter()
                .take(3)
                .any(|s| s.rsplit("::").next() == Some(expected)),
            "{names:?}"
        );
    }
    Ok(())
}

#[test]
fn find_pairs_independent_operations_by_name_and_file() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    fs::write(
        root.join("receipt.py"),
        "def deliver_mail(mail): return mail.send()\n",
    )?;
    fs::write(
        root.join("limits.py"),
        "def batch_size(items): return len(items)\n",
    )?;
    let mut source = String::new();
    for n in 0..15 {
        source.push_str(&format!(
            "def preview_{n}(batch, size, delivery): return delivery(batch[:size])\n"
        ));
    }
    fs::write(root.join("demo.py"), source)?;
    for query in [
        "find both receipt delivery and batch size",
        "find both batch size and receipt delivery",
    ] {
        let names = hit_names(&work, "root", query)?;
        for expected in ["deliver_mail", "batch_size"] {
            assert!(names.iter().take(5).any(|s| s == expected), "{names:?}");
        }
    }
    Ok(())
}

/// Both functions keep their names; the one that decides answers the question about the decision.
#[test]
fn find_follows_a_decision_that_moves_between_two_functions() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let decision = "    if used > allowed:\n        raise QuotaExceeded(\"request rejected\")\n";
    for (root, helper, wrapper) in [("inner", decision, ""), ("outer", "", decision)] {
        fs::create_dir(work.0.join(root))?;
        fs::write(
            work.0.join(root).join("quota.py"),
            format!(
                "class QuotaExceeded(Exception):\n    pass\n\n\
                 def limit_text(value):\n    return value.strip()\n\n\
                 def read_limit(text):\n    return int(limit_text(text))\n\n\
                 def check_limit(used, text):\n    allowed = read_limit(text)\n{helper}    return allowed\n\n\
                 def limit_guard(used, text):\n    allowed = check_limit(used, text)\n{wrapper}    return allowed\n"
            ),
        )?;
    }
    for (root, decides) in [("inner", "check_limit"), ("outer", "limit_guard")] {
        for (query, expected) in [
            (
                "where is a request rejected when it exceeds the limit",
                decides,
            ),
            ("reject a request over the quota limit", decides),
            ("read limit", "read_limit"),
            ("convert limit text to a number", "limit_text"),
            ("limit guard", "limit_guard"),
        ] {
            let names = hit_names(&work, root, query)?;
            assert_eq!(
                names.first().map(String::as_str),
                Some(expected),
                "{root}: {query}: {names:?}"
            );
        }
    }
    Ok(())
}

/// The excerpt, neighbours and tests of a clear first hit leave room for the names of the next.
#[test]
fn json_details_never_hide_that_there_are_other_hits() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let home = work
        .0
        .join("root/packages/maintenance/src/nightly/rotation/of/old/archives");
    fs::create_dir_all(&home)?;
    let mut source = String::from("def rotate_archive(first, second):\n");
    for number in 0..12 {
        source.push_str(&format!(
            "    rotate_step_with_a_long_name_{number} = first + second  # rotate archive number {number} of the archive\n"
        ));
    }
    source.push_str("    return first\n\n");
    for number in 0..8 {
        source.push_str(&format!(
            "def nightly_job_with_a_long_name_{number}():\n    return rotate_archive(1, 2)\n\n"
        ));
        source.push_str(&format!(
            "def test_nightly_job_with_a_long_name_{number}():\n    rotate_archive(1, 2)\n\n"
        ));
    }
    source.push_str("def archive_label():\n    return 'archive'\n\ndef archive_owner():\n    return 'archive'\n");
    fs::write(home.join("archive.py"), source)?;
    let names = hit_names(&work, "root", "rotate archive")?;
    assert_eq!(names.first().map(String::as_str), Some("rotate_archive"));
    assert!(names.len() >= 4, "{names:?}");
    let prose = hit_names(&work, "root", "rotate the old archive nightly")?;
    assert!(prose.len() >= 6, "{prose:?}");
    Ok(())
}

#[test]
fn independent_names_beat_a_link_on_only_one_side() -> Result<(), Box<dyn Error>> {
    let work = TempDir::new()?;
    let root = work.0.join("root");
    fs::create_dir(&root)?;
    let mut source = String::from(
        "def restore_view_direction(view): return view.reverse()\ndef load_view(view): return restore_view_direction(view)\n",
    );
    for n in 0..24 {
        source.push_str(&format!("def preview_{n}(view): return load_view(view) # view direction restoration query logging\n"));
    }
    fs::write(root.join("views.py"), source)?;
    fs::write(
        root.join("events.py"),
        "def log_query(value): return save(value)\n",
    )?;
    for query in [
        "find both query logging and view direction restoration",
        "find both view direction restoration and query logging",
    ] {
        let names = hit_names(&work, "root", query)?;
        for expected in ["restore_view_direction", "log_query"] {
            assert!(
                names.iter().take(3).any(|name| name == expected),
                "{names:?}"
            );
        }
    }
    Ok(())
}
