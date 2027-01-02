//! Fact extraction: content bytes to per-file facts (`docs/documentation.md`, Facts). Pure; no IO.

#[cfg(any(
    feature = "lang-csharp",
    feature = "lang-java",
    feature = "lang-php",
    feature = "lang-typescript"
))]
mod annotated_routes;
mod ansible;
mod apex;
mod assets;
mod bindings;
#[cfg(feature = "lang-php")]
mod blade;
mod build_manifests;
#[cfg(feature = "lang-c")]
mod c_specifiers;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-kotlin",
    feature = "lang-scala",
    feature = "lang-groovy",
    feature = "lang-dart",
    feature = "lang-swift"
))]
pub mod call_arguments;
mod cobol;
mod cobol_words;
#[cfg(any(
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-objc",
    feature = "lang-php",
    feature = "lang-scala",
    feature = "lang-swift",
    feature = "lang-vbnet"
))]
mod code_tokens;
mod config;
mod constant_reads;
mod contracts;
#[cfg(feature = "lang-cpp")]
mod cpp_types;
#[cfg(feature = "lang-csharp")]
mod csharp_commands;
#[cfg(feature = "lang-csharp")]
mod csharp_routes;
#[cfg(feature = "lang-csharp")]
mod csharp_values;
#[cfg(feature = "lang-csharp")]
pub use csharp_values::property_of;
pub mod call_outcomes;
mod css;
#[cfg(feature = "lang-dart")]
mod dart_routes;
#[cfg(feature = "lang-dart")]
mod dart_values;
mod dbt;
mod declared_names;
#[cfg(any(
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-objc",
    feature = "lang-php",
    feature = "lang-scala",
    feature = "lang-swift",
    feature = "lang-vbnet"
))]
mod declared_parts;
mod documents;
#[cfg(feature = "lang-javascript")]
mod ejs;
#[cfg(feature = "lang-elixir")]
mod elixir_routes;
pub mod engine;
mod fast;
#[cfg(any(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-swift",
    feature = "lang-zig"
))]
pub mod field_uses;
#[cfg(feature = "lang-fortran")]
mod fortran_values;
mod found_refs;
#[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
mod function_pointers;
#[cfg(feature = "lang-go")]
mod go_embed;
#[cfg(feature = "lang-go")]
mod go_routes;
#[cfg(test)]
mod golden;
pub mod grammars;
mod hcl;
mod hcl_syntax;
mod html;
#[cfg(any(
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-objc",
    feature = "lang-swift"
))]
mod introduced_names;
mod jcl;
mod jinja;
#[cfg(feature = "lang-python")]
mod jinja_python;
#[cfg(feature = "lang-javascript")]
mod js_commands;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
mod js_parts;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
mod js_patterns;
#[cfg(feature = "lang-javascript")]
mod js_routes;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
mod js_types;
pub mod json;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
mod json_reads;
#[cfg(feature = "lang-julia")]
mod julia_values;
#[cfg(feature = "lang-kotlin")]
mod kotlin_routes;
#[cfg(feature = "lang-kotlin")]
mod kotlin_values;
#[cfg(any(feature = "lang-java", feature = "lang-csharp"))]
mod lambda_results;
pub mod lang;
#[cfg(feature = "lang-commonlisp")]
mod lisp_forms;
#[cfg(feature = "lang-lua")]
mod lua_values;
pub mod manifest;
pub mod markdown;
#[cfg(any(feature = "lang-elixir", feature = "lang-erlang"))]
mod marked_constants;
mod markup;
#[cfg(any(feature = "lang-php", feature = "lang-csharp"))]
mod messages;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
mod narrowing;
#[cfg(feature = "lang-ocaml")]
mod ocaml_scopes;
mod operators;
mod order;
mod outside_names;
mod paired;
#[cfg(test)]
mod proven;
pub use paired::Lexed;
#[cfg(any(
    feature = "lang-javascript",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-typescript"
))]
mod handed;
#[cfg(feature = "lang-pascal")]
mod pascal_values;
#[cfg(feature = "lang-php")]
mod php_routes;
#[cfg(feature = "lang-php")]
mod php_values;
pub mod powershell;
#[cfg(any(
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-objc"
))]
mod preprocessor;
mod prose;
#[cfg(feature = "lang-python")]
mod python_routes;
#[cfg(feature = "lang-python")]
pub mod python_types;
#[cfg(test)]
mod query_cost;
#[cfg(feature = "lang-r")]
mod r_values;
#[cfg(feature = "lang-csharp")]
pub mod razor;
#[cfg_attr(
    not(all(
        feature = "lang-csharp",
        feature = "lang-elixir",
        feature = "lang-go",
        feature = "lang-java",
        feature = "lang-javascript",
        feature = "lang-php",
        feature = "lang-python",
        feature = "lang-ruby",
        feature = "lang-rust"
    )),
    expect(dead_code, reason = "each language uses a part")
)]
mod registrations;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
mod require;
pub mod robot;
pub mod robot_words;
mod route_reader;
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
mod route_uses;
pub(crate) mod routes;
#[cfg(feature = "lang-ruby")]
mod ruby_routes;
#[cfg(feature = "lang-ruby")]
mod ruby_values;
#[cfg(feature = "lang-rust")]
mod rust_routes;
#[cfg(feature = "lang-rust")]
mod rust_values;
mod salesforce;
mod sections;
pub mod sfc;
pub mod site_guards;
mod small_routes;
#[cfg(feature = "lang-solidity")]
mod solidity_types;
mod sql;
#[cfg(any(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-swift",
    feature = "lang-zig"
))]
pub mod sql_columns;
mod sql_statements;
mod sql_tokens;
#[cfg(feature = "lang-swift")]
mod swift_routes;
#[cfg(feature = "lang-swift")]
mod swift_values;
mod tasks;
mod template;
mod terms;
pub mod test_checks;
#[cfg(any(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-swift",
    feature = "lang-zig"
))]
mod token_text;
mod tree_reads;
mod units;
#[cfg(any(
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-objc",
    feature = "lang-php",
    feature = "lang-scala",
    feature = "lang-swift",
    feature = "lang-vbnet"
))]
mod value_reads;
pub mod word;
#[cfg(any(feature = "lang-java", feature = "lang-csharp", feature = "lang-dart"))]
mod written_types;
#[cfg(feature = "lang-csharp")]
pub mod xaml;
mod yaml;
#[cfg(feature = "lang-zig")]
mod zig_values;

use crate::domain::corpus::FileRecord;
use crate::domain::facts::{Coverage, Facts, SourceIdentityKind, Symbol};
use crate::domain::filetype::{Class, FileType};
use crate::domain::role::{self, Role};

/// Rows of a CSV or TSV file that reach search.
const CSV_INDEXED_ROWS: usize = 2000;
/// Bumped whenever extraction code changes output, so existing indexes rebuild.
const EXTRACTION_VERSION: u32 = 425;

/// Keeps the whole parameter lists of functions whose signature is cut. A build with none of the
/// languages that read arguments leaves them out.
#[cfg(any(feature = "lang-typescript", feature = "lang-cpp"))]
fn whole_parameters(content: &[u8], spans: &engine::Spans, facts: &mut Facts) {
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-kotlin",
        feature = "lang-scala",
        feature = "lang-groovy",
        feature = "lang-dart",
        feature = "lang-swift"
    ))]
    call_arguments::add_parameters(&String::from_utf8_lossy(content), spans, facts);
    let _ = (content, spans, facts);
}

/// Extraction version stored in the index: [`EXTRACTION_VERSION`] combined with a hash of every
/// compiled-in query, so a changed query re-extracts without a manual bump.
pub fn extraction_version() -> u32 {
    let mut hash = xxhash_rust::xxh3::xxh3_64(&EXTRACTION_VERSION.to_le_bytes());
    for pack in lang::all_packs() {
        hash ^= xxhash_rust::xxh3::xxh3_64(pack.query.as_bytes())
            .rotate_left(u32::from(pack.file_type as u8));
    }
    (hash ^ (hash >> 32)) as u32
}

/// Extracts the facts of one file of an extracted role.
pub fn extract(record: &FileRecord, content: &[u8]) -> Facts {
    let mut facts = extract_inner(record, content, false).facts;
    let cut = cut_parent_cycles(&mut facts.symbols);
    debug_assert!(!cut, "a symbol of {} is around itself", record.path);
    sort_bindings(&mut facts);
    facts
}

/// The passes over the words of a file add their bindings behind the others; the resolver looks a
/// line up in halves. An identity that names a binding by its place moves with it.
fn sort_bindings(facts: &mut Facts) {
    if facts.bindings.is_sorted_by_key(order::binding_line) {
        return;
    }
    let Some(identities) = &mut facts.source_identities else {
        facts.bindings.sort_by_key(order::binding_line);
        return;
    };
    if !identities
        .iter()
        .any(|identity| identity.kind == SourceIdentityKind::PythonContextBindingCall)
    {
        facts.bindings.sort_by_key(order::binding_line);
        identities.sort_by_key(order::identity_key);
        return;
    }
    let mut order: Vec<u32> = (0..facts.bindings.len() as u32).collect();
    order.sort_by_key(|&at| facts.bindings[at as usize].line);
    let mut places = vec![0; order.len()];
    for (place, &at) in (0..).zip(&order) {
        places[at as usize] = place;
    }
    for identity in identities.iter_mut() {
        if identity.kind == SourceIdentityKind::PythonContextBindingCall
            && let Some(&place) = places.get(identity.index as usize)
        {
            identity.index = place;
        }
    }
    identities.sort_by_key(order::identity_key);
    // Each swap puts one binding at its final index. Carry its destination with it.
    for from in 0..places.len() {
        while places[from] as usize != from {
            let to = places[from] as usize;
            facts.bindings.swap(from, to);
            places.swap(from, to);
        }
    }
}

/// Every pass over the graph walks from a symbol to the outermost one around it. A reader that
/// puts a symbol into itself would keep them walking until the memory is used up.
fn cut_parent_cycles(symbols: &mut [Symbol]) -> bool {
    let mut cut = false;
    for at in 0..symbols.len() {
        // A cycle has at least one symbol that does not stand behind its parent.
        if symbols[at]
            .parent
            .is_none_or(|parent| (parent as usize) < at)
        {
            continue;
        }
        let mut around = symbols[at].parent;
        let mut steps = 0;
        while let Some(parent) = around.filter(|_| steps <= symbols.len()) {
            around = symbols.get(parent as usize).and_then(|outer| outer.parent);
            steps += 1;
        }
        if around.is_some() {
            symbols[at].parent = None;
            cut = true;
        }
    }
    cut
}

/// Extracts the usual facts plus transient, complete declaration identities for diff analysis.
pub fn extract_with_identities(record: &FileRecord, content: &[u8]) -> engine::Parsed {
    extract_inner(record, content, true)
}

fn extract_inner(record: &FileRecord, content: &[u8], capture_identities: bool) -> engine::Parsed {
    if matches!(
        record.file_type,
        Some(FileType::Vue | FileType::Svelte | FileType::Astro)
    ) {
        let mut parsed = sfc::extract(record, content, capture_identities);
        css::class_usages(
            &record.path,
            &String::from_utf8_lossy(content),
            &mut parsed.facts,
        );
        if record.role == Role::Src {
            terms::add(content, &mut parsed.facts, &parsed.spans, true);
        }
        parsed.facts.lines = count_lines(content);
        return parsed;
    }
    if record.file_type == Some(FileType::Html) && record.role == Role::Doc {
        let text = String::from_utf8_lossy(content);
        if !jinja::is_template(&record.path, &text) {
            return html::extract(record, content, None, capture_identities);
        }
        let page = jinja::page(&text);
        let mut parsed = html::extract(record, content, Some(&page), capture_identities);
        jinja::add(&text, false, &mut parsed.facts);
        if capture_identities {
            parsed.identities.resize(parsed.facts.symbols.len(), None);
        }
        return parsed;
    }
    if record.file_type == Some(FileType::Css) {
        let text = String::from_utf8_lossy(content);
        let mut facts = css::extract(&text, !record.path.ends_with(".css"));
        // A bundle names files but has no rule anyone reads or edits.
        if role::is_minified(content) {
            facts.symbols.clear();
        }
        facts.lines = count_lines(content);
        return without_identities(facts, capture_identities);
    }
    #[cfg(feature = "lang-php")]
    if record.file_type == Some(FileType::Blade) && record.role != Role::Gen {
        let mut parsed = blade::extract(record, content, capture_identities);
        let text = String::from_utf8_lossy(content);
        css::class_usages(&record.path, &text, &mut parsed.facts);
        // A line with `\App\Row::MAX` can hold a path as well.
        let imports = std::mem::take(&mut parsed.facts.imports);
        assets::literal_paths(&text, &mut parsed.facts);
        parsed.facts.imports = imports;
        parsed.facts.lines = count_lines(content);
        return parsed;
    }
    #[cfg(feature = "lang-javascript")]
    if record.file_type == Some(FileType::Ejs) && record.role != Role::Gen {
        let mut parsed = ejs::extract(record, content, capture_identities);
        let text = String::from_utf8_lossy(content);
        css::class_usages(&record.path, &text, &mut parsed.facts);
        assets::literal_paths(&text, &mut parsed.facts);
        parsed.facts.lines = count_lines(content);
        return parsed;
    }
    #[cfg(feature = "lang-csharp")]
    if record.file_type == Some(FileType::Xaml) && record.role != Role::Gen {
        let mut parsed = xaml::extract(record, content, capture_identities);
        parsed.facts.lines = count_lines(content);
        return parsed;
    }
    #[cfg(feature = "lang-csharp")]
    if record.file_type == Some(FileType::Razor) && !matches!(record.role, Role::Gen) {
        let mut parsed = razor::extract(record, content, capture_identities);
        let text = String::from_utf8_lossy(content);
        css::class_usages(&record.path, &text, &mut parsed.facts);
        assets::literal_paths(&text, &mut parsed.facts);
        parsed.facts.lines = count_lines(content);
        return parsed;
    }
    if let Some(
        file_type @ (FileType::Text
        | FileType::Rst
        | FileType::Org
        | FileType::AsciiDoc
        | FileType::Csv
        | FileType::Tex),
    ) = record.file_type
        && matches!(record.role, Role::Doc | Role::Config)
    {
        let text = String::from_utf8_lossy(content);
        let mut facts = prose::extract(file_type, &text);
        facts.lines = count_lines(content);
        if jinja::is_template(&record.path, &text) {
            jinja::add(&text, false, &mut facts);
        }
        if record.role == Role::Config {
            config::extract(&record.path, file_type, &text, &mut facts);
            config::retain_in_root_paths(&record.path, file_type, &mut facts);
        }
        if file_type == FileType::Text && units::extract(&record.path, &text, &mut facts) {
            return without_identities(facts, capture_identities);
        }
        if file_type == FileType::Csv {
            // A data table: its first rows say what it holds, the rest would only add sections.
            let head: String = text
                .lines()
                .take(CSV_INDEXED_ROWS)
                .collect::<Vec<_>>()
                .join("\n");
            sections::index_lines(&mut facts, &head);
            if text.lines().nth(CSV_INDEXED_ROWS).is_some() {
                facts.coverage = facts.coverage.max(Coverage::MatchLimit);
            }
        } else {
            sections::index_lines(&mut facts, &text);
        }
        if small_routes::is_play(&record.path) {
            small_routes::play(&text, &mut facts);
        }
        return without_identities(facts, capture_identities);
    }
    if record.file_type == Some(FileType::Jinja) && record.role != Role::Gen {
        let text = String::from_utf8_lossy(content);
        let mut facts = Facts::default();
        jinja::add(&text, true, &mut facts);
        css::class_usages(&record.path, &text, &mut facts);
        assets::literal_paths(&text, &mut facts);
        facts.lines = count_lines(content);
        return without_identities(facts, capture_identities);
    }
    if record.role != Role::Gen
        && matches!(
            record.file_type,
            Some(FileType::Cobol | FileType::Jcl | FileType::Cics)
        )
    {
        let text = cobol_words::decoded(content);
        let mut facts = match record.file_type {
            Some(FileType::Cobol) => cobol::extract(&text),
            _ => jcl::extract(&record.path, &text),
        };
        facts.lines = count_lines(content);
        return without_identities(facts, capture_identities);
    }
    let document = match record.file_type {
        Some(FileType::Pdf) => Some(documents::pdf(content)),
        Some(FileType::Docx) => Some(documents::docx(content)),
        Some(FileType::Xlsx) => Some(documents::xlsx(content)),
        Some(FileType::Pptx) => Some(documents::pptx(content)),
        Some(FileType::OpenDocument) => Some(documents::opendocument(content)),
        Some(FileType::Rtf) => Some(documents::rtf(content)),
        Some(FileType::LegacyOffice) => Some(documents::legacy_office(&record.path, content)),
        Some(FileType::Image | FileType::Svg | FileType::Video | FileType::Audio) => {
            let mut facts = assets::extract(&record.path, content);
            if record.file_type == Some(FileType::Svg) {
                facts.lines = count_lines(content);
            }
            Some(facts)
        }
        _ => None,
    };
    if let Some(facts) = document {
        return without_identities(facts, capture_identities);
    }
    if record.file_type == Some(FileType::Markdown) {
        let text = String::from_utf8_lossy(content);
        let mut facts = markdown::extract(&text);
        facts.lines = count_lines(content);
        sections::index_text(&mut facts, markdown::body_lines(&text));
        return without_identities(facts, capture_identities);
    }
    let capture_sql = matches!(record.role, Role::Src | Role::Test | Role::Gen)
        && record.file_type.is_some_and(FileType::is_code);
    // The reader takes the source as it is; only the grammar needs `;` behind each statement.
    #[cfg(feature = "lang-groovy")]
    let groovy = (record.file_type == Some(FileType::Groovy))
        .then(|| {
            fast::read(
                FileType::Groovy,
                &record.path,
                content,
                capture_identities,
                capture_sql,
                &lang::groovy::PACK.hooks,
            )
        })
        .flatten();
    #[cfg(not(feature = "lang-groovy"))]
    let groovy: Option<engine::Parsed> = None;
    #[cfg(feature = "lang-groovy")]
    let terminated;
    #[cfg(feature = "lang-groovy")]
    let content = if record.file_type == Some(FileType::Groovy) && groovy.is_none() {
        terminated = lang::groovy::terminate_statements(content);
        terminated.as_slice()
    } else {
        content
    };
    // Delphi and Lazarus forms are component trees, Lazarus packages XML: no Pascal source.
    #[cfg(feature = "lang-pascal")]
    if record.file_type == Some(FileType::Pascal) {
        let lower = record.path.to_ascii_lowercase();
        if lower.ends_with(".dfm") || lower.ends_with(".lfm") {
            let mut facts = lang::pascal::form(&record.path, &String::from_utf8_lossy(content));
            facts.lines = count_lines(content);
            return without_identities(facts, capture_identities);
        }
        if lower.ends_with(".lpk") {
            return without_identities(
                Facts {
                    lines: count_lines(content),
                    ..Facts::default()
                },
                capture_identities,
            );
        }
    }
    #[cfg(feature = "lang-commonlisp")]
    let renamed;
    #[cfg(feature = "lang-commonlisp")]
    let content = if record.file_type == Some(FileType::Lisp)
        && let Some(rewritten) = lang::commonlisp::mask(content)
    {
        renamed = rewritten;
        renamed.as_slice()
    } else {
        content
    };
    #[cfg(feature = "lang-pascal")]
    let known;
    #[cfg(feature = "lang-pascal")]
    let content = if record.file_type == Some(FileType::Pascal)
        && let Some(rewritten) = lang::pascal::mask(content)
    {
        known = rewritten;
        known.as_slice()
    } else {
        content
    };
    #[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
    let masked;
    #[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
    let content = if matches!(
        record.file_type,
        Some(FileType::C | FileType::Cpp | FileType::ObjC)
    ) && let Some(rewritten) = lang::c::mask_platform_macros(content)
    {
        masked = rewritten;
        masked.as_slice()
    } else {
        content
    };
    #[cfg(feature = "lang-c")]
    let mut heads = None;
    #[cfg(feature = "lang-c")]
    let readable;
    #[cfg(feature = "lang-c")]
    let content = if matches!(record.file_type, Some(FileType::C | FileType::ObjC))
        && let Some((bytes, rewritten)) =
            c_specifiers::rewrite(content, record.file_type == Some(FileType::ObjC))
    {
        readable = bytes;
        heads = Some(rewritten);
        readable.as_slice()
    } else {
        content
    };
    #[cfg(feature = "lang-bash")]
    let bats_file = record.file_type == Some(FileType::Bash)
        && role::is_test_path(FileType::Bash, &record.path);
    #[cfg(feature = "lang-bash")]
    let bats = if bats_file {
        lang::bash::BatsSource::prepare(content)
    } else {
        None
    };
    #[cfg(feature = "lang-bash")]
    let content = bats
        .as_ref()
        .map_or(content, |source| source.bytes.as_slice());
    #[cfg(feature = "lang-bash")]
    let unescaped;
    #[cfg(feature = "lang-bash")]
    let content = if record.file_type == Some(FileType::Bash)
        && let Some(rewritten) = lang::bash::unescape_source_commands(content)
    {
        unescaped = rewritten;
        unescaped.as_slice()
    } else {
        content
    };
    #[cfg(feature = "lang-rust")]
    let unwrapped;
    #[cfg(feature = "lang-rust")]
    let content = if record.file_type == Some(FileType::Rust)
        && let Some(rewritten) = fast::rust::unwrapped_items(content, &lang::rust::PACK.hooks)
    {
        unwrapped = rewritten;
        unwrapped.as_slice()
    } else {
        content
    };
    // World of Warcraft `.toc` files list the addon's files; they are no Lua source.
    let toc = record.path.ends_with(".toc");
    let grammar = record
        .file_type
        .filter(|_| !toc)
        .and_then(|file_type| lang::lookup_for_source(file_type, &record.path, Some(content)));
    #[cfg(feature = "lang-vbnet")]
    let own = (record.file_type == Some(FileType::VbNet)).then(|| {
        let hooks = &lang::vbnet::HOOKS;
        fast::vbnet::extract(
            &record.path,
            content,
            capture_identities,
            capture_sql,
            hooks,
        )
    });
    #[cfg(not(feature = "lang-vbnet"))]
    let own: Option<engine::Parsed> = None;
    let own = own.or(groovy).or_else(|| match record.file_type {
        Some(FileType::Apex) => Some(apex::extract(&String::from_utf8_lossy(content))),
        Some(FileType::PowerShell) => Some(powershell::extract(
            &record.path,
            &String::from_utf8_lossy(content),
        )),
        _ => None,
    });
    let parsed_with_grammar = own.is_some() || grammar.is_some();
    let parsed = own
        .or_else(|| {
            grammar.map(|(pack, language, query)| {
                let mut post_parse: smallvec::SmallVec<[engine::PostParse; 3]> =
                    smallvec::SmallVec::new();
                #[cfg(feature = "lang-bash")]
                if pack.file_type == FileType::Bash {
                    post_parse.push(lang::bash::post_parse);
                }
                // Before the scopes of Lua, which also judge the reads found here.
                post_parse.extend(tree_reads::hook(pack.file_type));
                #[cfg(feature = "lang-lua")]
                if pack.file_type == FileType::Lua {
                    post_parse.push(lang::lua::scope_bindings);
                }
                #[cfg(feature = "lang-commonlisp")]
                if pack.file_type == FileType::Lisp {
                    post_parse.push(lisp_forms::post_parse);
                }
                #[cfg(feature = "lang-solidity")]
                if pack.file_type == FileType::Solidity {
                    post_parse.push(solidity_types::post_parse);
                }
                #[cfg(feature = "lang-ocaml")]
                if pack.file_type == FileType::OCaml {
                    post_parse.push(ocaml_scopes::post_parse);
                }
                if capture_sql {
                    post_parse.push(sql::post_parse);
                }
                #[cfg(feature = "lang-bash")]
                let identities = capture_identities && !bats_file;
                #[cfg(not(feature = "lang-bash"))]
                let identities = capture_identities;
                // Fast extractors (TASK 227) skim the token stream and must produce byte-identical
                // facts or bail; a bail runs the engine path below unchanged.
                if let Some(parsed) = fast::read(
                    pack.file_type,
                    &record.path,
                    content,
                    identities,
                    capture_sql,
                    &pack.hooks,
                ) {
                    return parsed;
                }
                #[cfg_attr(not(feature = "lang-rust"), expect(unused_mut))]
                let mut parsed = engine::extract_with_post_parse(
                    &language,
                    query,
                    &pack.hooks,
                    &record.path,
                    content,
                    capture_identities,
                    &post_parse,
                );
                #[cfg(feature = "lang-rust")]
                if pack.file_type == FileType::Rust {
                    let text = String::from_utf8_lossy(content);
                    let words = fast::lexer::Lexer::new_rs(text.as_bytes());
                    rust_values::add(&text, words, &mut parsed);
                }
                parsed
            })
        })
        .unwrap_or_else(|| {
            let mut parsed = engine::Parsed::default();
            if !toc
                && record.file_type.is_some_and(|file_type| {
                    // These have readers of their own below, no grammar.
                    file_type.class() == Class::Deep
                        && !matches!(
                            file_type,
                            FileType::Sql | FileType::Terraform | FileType::Robot
                        )
                })
            {
                parsed.facts.coverage = Coverage::NoGrammar;
            }
            parsed
        });
    let engine::Parsed {
        mut facts,
        spans,
        mut identities,
        incomplete,
    } = parsed;
    #[cfg(feature = "lang-bash")]
    if record.file_type == Some(FileType::Bash) && parsed_with_grammar && !incomplete {
        let source = bats.as_ref().map_or(content, |bats| bats.bytes.as_slice());
        fast::bash_variables::add(&record.path, source, &spans, &mut facts);
    }
    #[cfg(feature = "lang-bash")]
    if let Some(bats) = &bats {
        bats.restore(&mut facts, &spans);
    }
    #[cfg(feature = "lang-bash")]
    if bats_file && capture_identities && !incomplete {
        // Shell functions have no declared parameters. The full name is their
        // signature on both paths, even when a body edit changes parser choice.
        identities.resize(facts.symbols.len(), None);
        for (symbol, identity) in facts.symbols.iter().zip(&mut identities) {
            if symbol.kind() == crate::domain::facts::SymKind::Fn {
                *identity = Some(symbol.name.to_string());
            }
        }
    }
    if record.file_type == Some(FileType::Python)
        && let Some(marks) = robot::library_marks(&String::from_utf8_lossy(content))
    {
        let mut identities = facts
            .source_identities
            .take()
            .unwrap_or_default()
            .into_vec();
        identities.push(crate::domain::facts::SourceIdentity {
            kind: crate::domain::facts::SourceIdentityKind::RobotLibrary,
            index: 0,
            identity: marks,
        });
        identities.sort_by_key(crate::extract::order::identity_key);
        facts.source_identities = Some(identities.into_boxed_slice());
    }
    #[cfg(feature = "lang-python")]
    if record.file_type == Some(FileType::Python) && facts.coverage == Coverage::Complete {
        python_types::add(content, &spans, &mut facts);
    }
    #[cfg(feature = "lang-python")]
    if record.file_type == Some(FileType::Python) {
        jinja_python::add(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-kotlin",
        feature = "lang-scala",
        feature = "lang-groovy"
    ))]
    if let Some(
        file_type @ (FileType::Java
        | FileType::CSharp
        | FileType::Kotlin
        | FileType::Scala
        | FileType::Groovy),
    ) = record.file_type
    {
        let text = String::from_utf8_lossy(content);
        let texts = call_arguments::Texts::read(&text);
        if matches!(file_type, FileType::Java | FileType::CSharp) {
            call_arguments::add_names(file_type, &text, &texts, &spans, &mut facts);
            #[cfg(any(feature = "lang-java", feature = "lang-csharp"))]
            written_types::add(
                &text,
                &texts,
                &spans,
                file_type == FileType::CSharp,
                &mut facts,
            );
            #[cfg(any(feature = "lang-java", feature = "lang-csharp"))]
            lambda_results::add(file_type, &text, &mut facts);
        }
        #[cfg(feature = "lang-csharp")]
        let made = if file_type == FileType::CSharp {
            csharp_values::add_made(&text, &spans, &mut facts)
        } else {
            Vec::new()
        };
        #[cfg(not(feature = "lang-csharp"))]
        let made = Vec::new();
        call_arguments::add(file_type, &text, &texts, &spans, &mut facts, &made);
        call_arguments::add_parameters(&text, &spans, &mut facts);
        if file_type == FileType::CSharp {
            call_arguments::add_conversions(&text, &texts, &spans, &mut facts);
        }
        if matches!(file_type, FileType::Java | FileType::Groovy) {
            call_arguments::add_bodies(&text, &mut facts);
        }
        #[cfg(feature = "lang-java")]
        if file_type == FileType::Java {
            written_types::add_lambdas(&text, &texts, &spans, &mut facts);
        }
    }
    #[cfg(feature = "lang-pascal")]
    if record.file_type == Some(FileType::Pascal) {
        pascal_values::add(&String::from_utf8_lossy(content), &mut facts);
    }
    #[cfg(feature = "lang-fortran")]
    if record.file_type == Some(FileType::Fortran) {
        fortran_values::add(&record.path, &String::from_utf8_lossy(content), &mut facts);
    }
    #[cfg(feature = "lang-r")]
    if record.file_type == Some(FileType::R) {
        r_values::add(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(feature = "lang-julia")]
    if record.file_type == Some(FileType::Julia) {
        julia_values::add(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(feature = "lang-csharp")]
    if record.file_type == Some(FileType::CSharp) {
        let text = String::from_utf8_lossy(content);
        csharp_values::add(&record.path, &text, &spans, &mut facts);
        razor::results(&text, &mut facts);
    }
    #[cfg(feature = "lang-php")]
    if record.file_type == Some(FileType::Php) {
        let text = String::from_utf8_lossy(content);
        php_values::add(&text, &spans, &mut facts);
        blade::php(&record.path, &text, &spans, &mut facts);
    }
    #[cfg(feature = "lang-ruby")]
    if record.file_type == Some(FileType::Ruby) {
        ruby_values::add(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(feature = "lang-lua")]
    if record.file_type == Some(FileType::Lua) && !toc {
        lua_values::add(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(feature = "lang-zig")]
    if record.file_type == Some(FileType::Zig) {
        zig_values::add(
            &record.path,
            &String::from_utf8_lossy(content),
            &spans,
            &mut facts,
        );
    }
    #[cfg(feature = "lang-dart")]
    if record.file_type == Some(FileType::Dart) {
        let text = String::from_utf8_lossy(content);
        dart_values::add(&text, &spans, &mut facts);
        let texts = call_arguments::Texts::read(&text);
        written_types::add(&text, &texts, &spans, false, &mut facts);
        call_arguments::add_parameters(&text, &spans, &mut facts);
        if record.role == Role::Src {
            dart_routes::add(&text, &spans, &mut facts);
        }
    }
    #[cfg(feature = "lang-swift")]
    if record.file_type == Some(FileType::Swift) {
        let text = String::from_utf8_lossy(content);
        swift_values::add(&text, &spans, &mut facts);
        call_arguments::add_parameters(&text, &spans, &mut facts);
        if record.role == Role::Src {
            swift_routes::add(&text, &spans, &mut facts);
        }
    }
    #[cfg(feature = "lang-kotlin")]
    if record.file_type == Some(FileType::Kotlin) {
        lang::kotlin::receiver_lambda_bindings(content, &mut facts);
        kotlin_values::add(&String::from_utf8_lossy(content), &spans, &mut facts);
        if record.role == Role::Src {
            kotlin_routes::add(&String::from_utf8_lossy(content), &spans, &mut facts);
        }
    }
    #[cfg(feature = "lang-typescript")]
    if record.file_type == Some(FileType::TypeScript) {
        whole_parameters(content, &spans, &mut facts);
    }
    #[cfg(feature = "lang-rust")]
    if record.file_type == Some(FileType::Rust) {
        rust_values::add_headers(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(feature = "lang-cpp")]
    if record.file_type == Some(FileType::Cpp) {
        lang::c::cpp_operator_references(content, &mut facts);
        cpp_types::add(content, &mut facts);
        whole_parameters(content, &spans, &mut facts);
    }
    #[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
    if matches!(
        record.file_type,
        Some(FileType::C | FileType::Cpp | FileType::ObjC)
    ) {
        lang::c::macro_references(content, &mut facts);
        function_pointers::add(content, &mut facts);
        introduced_names::end_with_block(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(feature = "lang-c")]
    if let Some(rewritten) = heads {
        c_specifiers::restore(rewritten, &mut facts);
    }
    #[cfg(any(
        feature = "lang-c",
        feature = "lang-cpp",
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-groovy",
        feature = "lang-java",
        feature = "lang-kotlin",
        feature = "lang-objc",
        feature = "lang-php",
        feature = "lang-scala",
        feature = "lang-swift",
        feature = "lang-vbnet"
    ))]
    if let Some(file_type) = record
        .file_type
        .filter(|_| parsed_with_grammar && !incomplete)
    {
        value_reads::add(file_type, content, &spans, &mut facts);
    }
    if let Some(file_type) = record.file_type.filter(|file_type| {
        parsed_with_grammar
            && !incomplete
            && matches!(file_type, FileType::Go | FileType::Ruby | FileType::Julia)
    }) {
        declared_names::add(file_type, content, &spans, &mut facts);
    }
    #[cfg(feature = "lang-julia")]
    if record.file_type == Some(FileType::Julia) && parsed_with_grammar && !incomplete {
        fast::julia_reads::add(content, &spans, &mut facts);
    }
    #[cfg(any(feature = "lang-elixir", feature = "lang-erlang"))]
    if let Some(file_type) = record
        .file_type
        .filter(|_| parsed_with_grammar && !incomplete)
    {
        marked_constants::add(file_type, content, &spans, &mut facts);
    }
    #[cfg(any(
        feature = "lang-csharp",
        feature = "lang-java",
        feature = "lang-php",
        feature = "lang-typescript"
    ))]
    if let Some(file_type) = record.file_type
        && record.role == Role::Src
        && matches!(
            file_type,
            FileType::Java
                | FileType::Kotlin
                | FileType::Groovy
                | FileType::TypeScript
                | FileType::CSharp
                | FileType::Php
        )
    {
        let text = String::from_utf8_lossy(content);
        annotated_routes::add(file_type, &text, &spans, &mut facts);
        #[cfg(feature = "lang-csharp")]
        if file_type == FileType::CSharp {
            csharp_routes::add(&text, &spans, &mut facts);
            csharp_commands::add(&text, &spans, &mut facts);
        }
    }
    #[cfg(feature = "lang-python")]
    if record.file_type == Some(FileType::Python) && record.role == Role::Src {
        let text = String::from_utf8_lossy(content);
        python_routes::add(&record.path, &text, &spans, &mut facts);
    }
    #[cfg(feature = "lang-rust")]
    if record.file_type == Some(FileType::Rust) && record.role == Role::Src {
        rust_routes::add(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    #[cfg(feature = "lang-elixir")]
    if record.file_type == Some(FileType::Elixir) {
        lang::beam::name_implementations(&mut facts);
        if record.role == Role::Src {
            elixir_routes::add(&String::from_utf8_lossy(content), &spans, &mut facts);
        }
    }
    #[cfg(feature = "lang-php")]
    if record.file_type == Some(FileType::Php) && record.role == Role::Src {
        let text = String::from_utf8_lossy(content);
        php_routes::add(&record.path, &text, &spans, &mut facts);
    }
    #[cfg(feature = "lang-ruby")]
    if record.file_type == Some(FileType::Ruby) && record.role != Role::Test {
        let text = String::from_utf8_lossy(content);
        ruby_routes::add(&record.path, &text, &spans, &mut facts);
    }
    #[cfg(feature = "lang-go")]
    if record.file_type == Some(FileType::Go) && record.role == Role::Src {
        go_routes::add(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    if let Some(file_type) = record.file_type.filter(|_| record.role == Role::Src) {
        small_routes::add(file_type, content, &spans, &mut facts);
    }
    let is_script = matches!(
        record.file_type,
        Some(FileType::TypeScript | FileType::JavaScript)
    );
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    if is_script && record.role != Role::Gen {
        let text = String::from_utf8_lossy(content);
        // The readers share the tokens; most files need none.
        #[cfg(feature = "lang-javascript")]
        let lexed = std::cell::OnceCell::new();
        #[cfg(feature = "lang-javascript")]
        let script = || lexed.get_or_init(|| ejs::Script::new(&text));
        #[cfg(feature = "lang-javascript")]
        js_patterns::add(&text, &|| &**script(), &mut facts);
        #[cfg(not(feature = "lang-javascript"))]
        let lexed = std::cell::OnceCell::new();
        #[cfg(not(feature = "lang-javascript"))]
        let script = || {
            let tokens = || fast::lexer::Lexer::new_ts(text.as_bytes());
            lexed.get_or_init(|| paired::Paired::new(&text, tokens()))
        };
        #[cfg(not(feature = "lang-javascript"))]
        js_patterns::add(&text, &script, &mut facts);
        #[cfg(feature = "lang-javascript")]
        ejs::host(&text, &script, &spans, &mut facts);
        json_reads::add(&text, &mut facts);
        #[cfg(feature = "lang-javascript")]
        if record.role == Role::Src {
            js_routes::add(&record.path, &text, &|| &**script(), &spans, &mut facts);
            js_commands::add(&text, &|| &**script(), &spans, &mut facts);
        }
    }
    if is_script && matches!(record.role, Role::Src | Role::Gen) {
        let text = String::from_utf8_lossy(content);
        routes::add(&record.path, &text, None, &mut facts);
        css::class_usages(&record.path, &text, &mut facts);
    }
    #[cfg(any(feature = "lang-php", feature = "lang-csharp"))]
    if let Some(file_type @ (FileType::Php | FileType::CSharp)) = record.file_type
        && parsed_with_grammar
        && !incomplete
    {
        messages::add(
            file_type,
            &String::from_utf8_lossy(content),
            &spans,
            &mut facts,
        );
    }
    // After every reader of routes: what declares an address asks for none.
    if let Some(file_type) = record.file_type
        && file_type.is_code()
        && parsed_with_grammar
        && !incomplete
    {
        outside_names::add(
            file_type,
            record.role == Role::Gen,
            &String::from_utf8_lossy(content),
            &spans,
            &mut facts,
        );
    }
    #[cfg(any(
        feature = "lang-csharp",
        feature = "lang-java",
        feature = "lang-kotlin",
        feature = "lang-swift"
    ))]
    if let Some(
        language @ (FileType::Java | FileType::CSharp | FileType::Kotlin | FileType::Swift),
    ) = record.file_type
    {
        #[cfg(feature = "lang-java")]
        if language == FileType::Java {
            introduced_names::end_with_body(&String::from_utf8_lossy(content), &spans, &mut facts);
        }
        // After every reader of types: what none of them has typed hides the names around it.
        introduced_names::add(
            language,
            &String::from_utf8_lossy(content),
            &spans,
            &mut facts,
        );
    }
    #[cfg(feature = "lang-lua")]
    if toc {
        lang::lua::toc_imports(&String::from_utf8_lossy(content), &mut facts);
    }
    if record.file_type == Some(FileType::Terraform) {
        hcl::extract(&record.path, &String::from_utf8_lossy(content), &mut facts);
    }
    if record.file_type == Some(FileType::Robot) {
        robot::extract(&String::from_utf8_lossy(content), &mut facts);
    }
    // SQL objects of `.sql` files; SQL statements in string literals of code.
    if record.file_type == Some(FileType::Sql) {
        let text = String::from_utf8_lossy(content);
        if dbt::is_generated(&text) {
            sql::objects(&dbt::plain(&text), &mut facts);
        } else {
            sql::objects(&text, &mut facts);
        }
        dbt::sql(&record.path, &text, &mut facts);
    } else if capture_sql && !parsed_with_grammar {
        sql::embedded_queries(&String::from_utf8_lossy(content), None, &mut facts);
    }
    #[cfg(feature = "lang-python")]
    if record.file_type == Some(FileType::Python) {
        dbt::python(&record.path, &String::from_utf8_lossy(content), &mut facts);
    }
    #[cfg(feature = "lang-groovy")]
    if record.file_type == Some(FileType::Groovy) {
        lang::groovy::bindings(content, &mut facts);
    }
    // Shell variables read without assignment count as environment only when written like
    // environment variables (`HOME`, `API_TOKEN`); `$1` and lowercase locals do not.
    if record.file_type == Some(FileType::Bash) {
        facts.envs.retain(|env| {
            env.name
                .starts_with(|ch: char| ch.is_ascii_uppercase() || ch == '_')
                && env
                    .name
                    .chars()
                    .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
        });
    }

    if record.file_type == Some(FileType::Xml) {
        let text = String::from_utf8_lossy(content);
        if jinja::is_template(&record.path, &text) {
            jinja::add(&text, false, &mut facts);
        }
    }
    if record.file_type == Some(FileType::Xml) {
        salesforce::extract(&record.path, &String::from_utf8_lossy(content), &mut facts);
    }
    let mut typescript_candidate = None;
    if matches!(record.role, Role::Config | Role::Manifest)
        && let Some(file_type) = record.file_type
    {
        let text = String::from_utf8_lossy(content);
        if record.role == Role::Config {
            typescript_candidate = config::extract(&record.path, file_type, &text, &mut facts);
        }
        match file_type {
            FileType::Proto => contracts::proto(&text, &mut facts),
            FileType::GraphQl => contracts::graphql(&text, &mut facts),
            FileType::Yaml if contracts::is_openapi(&text) => {
                contracts::openapi_yaml(&text, &mut facts)
            }
            FileType::Json if contracts::is_openapi(&text) => {
                contracts::openapi_json(&text, &mut facts)
            }
            _ => {}
        }
        match file_type {
            FileType::Make => tasks::makefile(&text, &mut facts),
            FileType::Dockerfile => tasks::dockerfile(&text, &mut facts),
            FileType::Yaml => {
                tasks::yaml(&record.path, &text, &mut facts);
                ansible::extract(&record.path, &text, &mut facts);
            }
            FileType::Json if role::file_name(&record.path) == "package.json" => {
                tasks::package_scripts(&text, &mut facts);
            }
            _ => {}
        }
    }
    if matches!(
        record.role,
        Role::Src | Role::Test | Role::Gen | Role::Config
    ) && !(record.role == Role::Config
        && matches!(record.file_type, Some(FileType::Json | FileType::Yaml)))
    {
        assets::literal_paths(&String::from_utf8_lossy(content), &mut facts);
    }
    if record.role == Role::Config
        && let Some(file_type) = record.file_type
    {
        config::retain_in_root_paths(&record.path, file_type, &mut facts);
    }
    // Test and generated bodies are left out: they rank below sources and would double the
    // index share.
    if record.role == Role::Src
        && record
            .file_type
            .is_some_and(|file_type| file_type.is_code())
    {
        let hash_comments = !matches!(
            record.file_type,
            Some(FileType::C | FileType::Cpp | FileType::ObjC | FileType::CSharp | FileType::Swift)
        );
        terms::add(content, &mut facts, &spans, hash_comments);
    }
    if record.file_type == Some(FileType::TypeScript)
        && matches!(record.role, Role::Src | Role::Test)
    {
        terms::typescript_candidates(content, &mut facts.terms);
    }
    #[cfg(feature = "lang-php")]
    if record.file_type == Some(FileType::Php) {
        php_values::qualified(&String::from_utf8_lossy(content), &spans, &mut facts);
    }
    facts.lines = count_lines(content);
    if record.role == Role::Manifest
        || (record.role == Role::Config
            && (manifest::is_project_config(role::file_name(&record.path))
                || manifest::is_deno_config(role::file_name(&record.path))))
    {
        let name = role::file_name(&record.path);
        let text = String::from_utf8_lossy(content);
        match manifest::parse_with_project_scope(name, &text) {
            Some((manifest, scope_identity)) => {
                facts.manifest = Some(manifest);
                if [".csproj", ".vbproj"]
                    .iter()
                    .any(|suffix| record.path.ends_with(suffix))
                {
                    facts.imports.extend(build_manifests::dotnet_usings(&text));
                    facts.package = build_manifests::root_namespace(&text);
                }
                if let Some(identity) = scope_identity {
                    push_identity(&mut facts, identity);
                }
            }
            None if matches!(name, "tsconfig.json" | "package.json") => push_identity(
                &mut facts,
                crate::domain::facts::SourceIdentity {
                    kind: if name == "tsconfig.json" {
                        crate::domain::facts::SourceIdentityKind::TypeScriptProject
                    } else {
                        crate::domain::facts::SourceIdentityKind::TypeScriptPackageType
                    },
                    index: 0,
                    identity: "unproven".to_owned(),
                },
            ),
            None => {}
        }
    } else if let Some(has_options) = typescript_candidate {
        facts.manifest = if has_options {
            manifest::parse_typescript_candidate(&String::from_utf8_lossy(content))
        } else {
            Some(crate::domain::facts::Manifest::default())
        };
    }
    facts.entry |= content.starts_with(b"#!");
    if capture_identities {
        identities.resize(facts.symbols.len(), None);
    }
    engine::Parsed {
        facts,
        spans,
        identities,
        incomplete,
    }
}

fn push_identity(facts: &mut Facts, identity: crate::domain::facts::SourceIdentity) {
    let mut identities = facts
        .source_identities
        .take()
        .map_or_else(Vec::new, |items| items.into_vec());
    identities.push(identity);
    identities.sort_unstable_by_key(crate::extract::order::identity_key);
    facts.source_identities = Some(identities.into_boxed_slice());
}

fn without_identities(facts: Facts, capture_identities: bool) -> engine::Parsed {
    let identities = if capture_identities {
        facts
            .symbols
            .iter()
            .map(|symbol| {
                (symbol.kind() == crate::domain::facts::SymKind::Heading)
                    .then(|| symbol.name.to_string())
            })
            .collect()
    } else {
        Vec::new()
    };
    engine::Parsed {
        facts,
        identities,
        ..engine::Parsed::default()
    }
}

pub fn count_lines(content: &[u8]) -> u32 {
    let newlines = content.iter().filter(|&&byte| byte == b'\n').count();
    let trailing = usize::from(!content.is_empty() && content.last() != Some(&b'\n'));
    u32::try_from(newlines + trailing).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage_of(path: &str, file_type: FileType, content: &str) -> Coverage {
        let record = FileRecord {
            path: path.to_owned(),
            size: content.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Src,
            file_type: Some(file_type),
        };
        extract(&record, content.as_bytes()).coverage
    }

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn bindings_are_sorted_with_what_names_them() {
        use crate::domain::facts::{Binding, SourceIdentity};
        let binding = |name: &str, line| Binding {
            scope: None,
            name: name.into(),
            type_name: "Row".into(),
            line,
            visibility: None,
            value_byte: 0,
            declared: true,
        };
        let mut facts = Facts {
            bindings: vec![
                binding("late", 9),
                binding("first", 2),
                binding("second", 2),
            ],
            source_identities: Some(
                vec![SourceIdentity {
                    kind: SourceIdentityKind::PythonContextBindingCall,
                    index: 0,
                    identity: "late".to_owned(),
                }]
                .into(),
            ),
            ..Facts::default()
        };
        sort_bindings(&mut facts);
        let names: Vec<&str> = facts.bindings.iter().map(|it| it.name.as_ref()).collect();
        assert_eq!(names, ["first", "second", "late"]);
        assert_eq!(
            facts.source_identity(SourceIdentityKind::PythonContextBindingCall, 2),
            Some("late")
        );
    }

    #[test]
    fn a_symbol_is_never_around_itself() {
        let chain = |parents: &[Option<u32>]| -> (bool, Vec<Option<u32>>) {
            let mut symbols: Vec<Symbol> = parents
                .iter()
                .map(|&parent| Symbol {
                    parent,
                    ..Symbol::default()
                })
                .collect();
            let cut = cut_parent_cycles(&mut symbols);
            (cut, symbols.iter().map(|symbol| symbol.parent).collect())
        };
        // Outer symbols may stand behind their parts.
        let whole = [Some(2), Some(0), None, Some(1)];
        assert_eq!(chain(&whole), (false, whole.to_vec()));
        assert_eq!(chain(&[Some(0), Some(0)]), (true, vec![None, Some(0)]));
        let (cut, parents) = chain(&[Some(2), Some(0), Some(1), Some(2)]);
        assert!(cut);
        assert_eq!(parents, [None, Some(0), Some(1), Some(2)]);
    }

    #[test]
    fn typescript_overload_recovery_requires_complete_interfaces() {
        for (src, want) in [
            (
                "interface F {\n  <A>(a:A): A\r\n  <B>(b:B): B\n}",
                Coverage::Complete,
            ),
            (
                "type F = {\n  <A>(a:A): A\n  <B>(b:B): B\n}",
                Coverage::Complete,
            ),
            (
                "interface F {\n  <A>(a:A): A\n  <B>(b:B): B\n}\nconst broken =",
                Coverage::ParseErrors,
            ),
            (
                "const answer = (x: number) => x\n  <T>(a:T): T",
                Coverage::ParseErrors,
            ),
        ] {
            assert_eq!(
                coverage_of("use.ts", FileType::TypeScript, src),
                want,
                "{src}"
            );
        }
    }

    #[cfg(feature = "lang-rust")]
    #[test]
    fn rust_capture_bound_coverage() {
        for bound in ["use<>", "use<'a, K,>", "use<'a, /* type */ K>"] {
            let source = format!("fn f<'a, K>() -> impl Sized + {bound} {{}}");
            assert_eq!(
                coverage_of("f.rs", FileType::Rust, &source),
                Coverage::Complete,
                "{bound}"
            );
        }
        for bound in [
            "use<'a, K, !>",
            "use<K K>",
            "use<K,,K>",
            "use<' >",
            "use",
            "use<",
        ] {
            let source = format!("fn f<'a, K>() -> impl Sized + {bound} {{}}");
            assert_eq!(
                coverage_of("f.rs", FileType::Rust, &source),
                Coverage::ParseErrors,
                "{bound}"
            );
        }
    }

    #[test]
    fn coverage_records_parse_errors_and_spares_own_extractors() {
        assert_eq!(
            coverage_of("a.go", FileType::Go, "package a\nfunc A() {}\n"),
            Coverage::Complete
        );
        assert_eq!(
            coverage_of("a.go", FileType::Go, "package a\nfunc A( {\n"),
            Coverage::ParseErrors
        );
        // These have readers of their own, so no grammar is missing.
        assert_eq!(
            coverage_of(
                "a.robot",
                FileType::Robot,
                "*** Tasks ***\nRun\n    Log    x\n"
            ),
            Coverage::Complete
        );
        assert_eq!(
            coverage_of("a.sql", FileType::Sql, "create table t (id int);\n"),
            Coverage::Complete
        );
        assert_eq!(
            coverage_of("a.tf", FileType::Terraform, "resource \"a\" \"b\" {}\n"),
            Coverage::Complete
        );
    }

    /// Grammar exploration for query work: prints the syntax tree of the file in
    /// `SILPHSCOPE_TREE_FILE` (type from its name). Development only:
    /// `SILPHSCOPE_TREE_FILE=x.m cargo test --release dump_tree -- --ignored --nocapture`.
    #[test]
    #[ignore = "development tool; needs SILPHSCOPE_TREE_FILE"]
    fn dump_tree() -> Result<(), Box<dyn std::error::Error>> {
        let Some(path) = std::env::var_os("SILPHSCOPE_TREE_FILE") else {
            return Ok(());
        };
        let path = std::path::PathBuf::from(path);
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let source = std::fs::read(&path)?;
        let file_type = match crate::domain::filetype::detect(name) {
            crate::domain::filetype::Detection::Known(file_type) => Some(file_type),
            crate::domain::filetype::Detection::Ambiguous(ambiguous) => {
                crate::domain::filetype::resolve_ambiguous(ambiguous, &source, false)
            }
            _ => None,
        }
        .ok_or_else(|| format!("no file type for {name}"))?;
        let Some((_, language, _)) = lang::lookup(file_type, name) else {
            return Err(format!("no grammar for {name}").into());
        };
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language)?;
        let tree = parser.parse(&source, None).ok_or("parse failed")?;
        let mut cursor = tree.walk();
        let mut depth = 0usize;
        loop {
            let node = cursor.node();
            if node.is_named() {
                let field = cursor
                    .field_name()
                    .map_or(String::new(), |field| format!("{field}: "));
                let text: String = node
                    .utf8_text(&source)
                    .unwrap_or_default()
                    .chars()
                    .take(60)
                    .map(|ch| if ch == '\n' { ' ' } else { ch })
                    .collect();
                println!(
                    "{}{field}{} {} | {text}",
                    "  ".repeat(depth),
                    node.kind(),
                    node.start_position().row + 1
                );
            }
            if cursor.goto_first_child() {
                depth += 1;
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return Ok(());
                }
                depth -= 1;
            }
        }
    }

    #[test]
    fn embedded_sql_uses_host_comment_boundaries() {
        for (path, file_type, source) in [
            (
                "query.go",
                FileType::Go,
                "package query\n// \"SELECT id FROM decoy\"\n/* unmatched \" */\nfunc load() { db.Query(\"SELECT id FROM users\") }\n",
            ),
            (
                "query.rs",
                FileType::Rust,
                "// \"SELECT id FROM decoy\"\n/* unmatched \" */\nfn load() { let _query = r#\"SELECT id FROM users\"#; }\n",
            ),
            (
                "query.py",
                FileType::Python,
                "# \"SELECT id FROM decoy\"\n# unmatched \"\ndef load():\n    return \"SELECT id FROM users\"\n",
            ),
            (
                "query.ts",
                FileType::TypeScript,
                "// \"SELECT id FROM decoy\"\n/* unmatched \" */\nfunction load() { return `SELECT id FROM users`; }\n",
            ),
            (
                "query.js",
                FileType::JavaScript,
                "// \"SELECT id FROM decoy\"\n/* unmatched \" */\nfunction load() { return 'SELECT id FROM users'; }\n",
            ),
            (
                "query.sh",
                FileType::Bash,
                "# \"SELECT id FROM decoy\"\n# unmatched \"\nload() { echo \"SELECT id FROM users\"; }\n",
            ),
        ] {
            let record = FileRecord {
                path: path.to_owned(),
                size: source.len() as u64,
                mtime_ns: 0,
                identity: None,
                hash: 0,
                role: Role::Src,
                file_type: Some(file_type),
            };
            let facts = extract(&record, source.as_bytes());
            assert_eq!(facts.coverage, Coverage::Complete, "{path}");
            let queries: Vec<_> = facts
                .refs
                .iter()
                .filter(|reference| reference.kind == crate::domain::facts::RefKind::Query)
                .map(|reference| reference.name.as_str())
                .collect();
            assert_eq!(queries, ["users"], "{path}");
        }
    }

    #[test]
    fn lines_count_a_missing_final_newline() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"a\nb"), 2);
    }

    #[test]
    fn text_manifests_are_parsed_not_read_as_prose() {
        let record = |path: &str, role: Role| FileRecord {
            path: path.to_owned(),
            size: 0,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role,
            file_type: Some(FileType::Text),
        };
        let cmake = extract(
            &record("CMakeLists.txt", Role::Manifest),
            b"include_directories(include)\n",
        );
        assert_eq!(
            cmake.manifest.map(|manifest| manifest.include_dirs),
            Some(vec!["include".to_owned()])
        );
        let remappings = extract(&record("remappings.txt", Role::Manifest), b"@oz/=lib/oz/\n");
        assert_eq!(
            remappings.manifest.map(|manifest| manifest.deps),
            Some(vec![("@oz/".to_owned(), "lib/oz/".to_owned())])
        );
        let notes = extract(&record("docs/notes.txt", Role::Doc), b"First line.\n");
        assert_eq!(notes.doc, "First line.");
    }

    #[test]
    fn bounded_csv_search_does_not_claim_complete_coverage() {
        let content = format!("{}tailquokkaz\n", "firstrow\n".repeat(CSV_INDEXED_ROWS));
        let record = FileRecord {
            path: "rows.csv".to_owned(),
            size: content.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Doc,
            file_type: Some(FileType::Csv),
        };
        let facts = extract(&record, content.as_bytes());
        assert_eq!(facts.coverage, Coverage::MatchLimit);
        assert!(
            !facts
                .symbols
                .iter()
                .any(|symbol| symbol.terms.contains("tailquokkaz"))
        );
        let complete = extract(&record, b"firstrow\ntailquokkaz\n");
        assert_eq!(complete.coverage, Coverage::Complete);
        assert!(
            complete
                .symbols
                .iter()
                .any(|symbol| symbol.terms.contains("tailquokkaz"))
        );
    }

    #[test]
    fn markdown_front_matter_does_not_become_a_section_heading() {
        let content = "---\ntitle: Guide\n---\n\nIntro paragraph.\n";
        let record = FileRecord {
            path: "guide.md".to_owned(),
            size: content.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Doc,
            file_type: Some(FileType::Markdown),
        };
        let facts = extract(&record, content.as_bytes());
        assert_eq!(facts.doc, "Guide: Intro paragraph.");
        assert!(
            facts
                .symbols
                .iter()
                .all(|symbol| !symbol.name.contains("title:")),
            "{:?}",
            facts
                .symbols
                .iter()
                .map(|symbol| symbol.name.as_ref())
                .collect::<Vec<_>>()
        );
        assert!(
            facts
                .symbols
                .iter()
                .any(|symbol| symbol.name == "Intro paragraph."),
            "body text stays searchable under its section heading"
        );
    }

    #[test]
    fn typescript_project_scope_is_persisted_with_manifest_facts() {
        let record = FileRecord {
            path: "tsconfig.json".to_owned(),
            size: 0,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Manifest,
            file_type: Some(FileType::Json),
        };
        let facts = extract(
            &record,
            br#"{"files":["a.ts","b.ts"],"include":["src/**/*.ts"],"exclude":["generated"],"compilerOptions":{"outDir":"dist","moduleDetection":"legacy"}}"#,
        );
        let identity = facts.source_identity(
            crate::domain::facts::SourceIdentityKind::TypeScriptProject,
            0,
        );
        let config = identity.and_then(crate::domain::facts::typescript_project_config);
        assert_eq!(
            config,
            Some(crate::domain::facts::TypeScriptProjectConfig {
                files: Some(vec!["a.ts".to_owned(), "b.ts".to_owned()]),
                include: Some(vec!["src/**/*.ts".to_owned()]),
                exclude: Some(vec!["generated".to_owned()]),
                out_dir: Some("dist".to_owned()),
                module_detection: Some("legacy".to_owned()),
                module: None,
                jsx: None,
            })
        );

        let unsupported = extract(&record, br#"{"extends":"../base/tsconfig.json"}"#);
        assert_eq!(
            unsupported.source_identity(
                crate::domain::facts::SourceIdentityKind::TypeScriptProject,
                0
            ),
            Some("unproven")
        );
    }

    #[test]
    fn typescript_package_type_is_persisted_with_manifest_facts() {
        let record = |source: &str| {
            let record = FileRecord {
                path: "package.json".to_owned(),
                size: 0,
                mtime_ns: 0,
                identity: None,
                hash: 0,
                role: Role::Manifest,
                file_type: Some(FileType::Json),
            };
            extract(&record, source.as_bytes())
        };
        let module = record(r#"{"type":"module"}"#);
        assert_eq!(
            module.source_identity(
                crate::domain::facts::SourceIdentityKind::TypeScriptPackageType,
                0
            ),
            Some("typescript_package:v1:module")
        );

        let absent = record(r#"{"name":"package"}"#);
        assert_eq!(
            absent.source_identity(
                crate::domain::facts::SourceIdentityKind::TypeScriptPackageType,
                0
            ),
            Some("typescript_package:v1:absent")
        );

        let invalid = record(r#"{"type":true}"#);
        assert_eq!(
            invalid.source_identity(
                crate::domain::facts::SourceIdentityKind::TypeScriptPackageType,
                0
            ),
            Some("unproven")
        );
    }

    #[test]
    fn html_extracts_only_enabled_inline_javascript_at_original_lines() {
        let record = FileRecord {
            path: "docs/page.html".to_owned(),
            size: 0,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Doc,
            file_type: Some(FileType::Html),
        };
        let source = concat!(
            "<!doctype html>\n",
            "<h1>Guide</h1>\n",
            "<!--\n",
            "<script>function commentOnly() { return ghost(); }</script>\n",
            "-->\n",
            "<style>\n",
            "<script>function styleOnly() { return ghost(); }</script>\n",
            "</style>\n",
            "<textarea>\n",
            "<script>function textOnly() { return ghost(); }</script>\n",
            "</textarea>\n",
            "<template>\n",
            "<script>function templateOnly() { return ghost(); }</script>\n",
            "</template>\n",
            "<script type=\"module\">\n",
            "function hydrate() {\n",
            "  return render();\n",
            "}\n",
            "</script>\n",
            "<script type=\"application/json\">\n",
            "function dataOnly() { return fake(); }\n",
            "</script>\n",
            "<script src=\"external.js\">\n",
            "function externalOnly() { return remote(); }\n",
            "</script>\n",
            "<script nomodule>\n",
            "function legacyOnly() { return legacy(); }\n",
            "</script>\n",
            "<script type=\"text/javascript; charset=utf-8\">\n",
            "function classic() { return hydrate(); }\n",
            "</script>\n",
            "<script language=\"javascript\">\n",
            "function legacyLanguage() { return classic(); }\n",
            "</script>\n",
            "<!DOCTYPE html PUBLIC \"<script>function doctypeOnly() { return fake(); }</script>\" \"x\">\n",
            "<![CDATA[\n",
            "<script>function cdataOnly() { return fake(); }</script>\n",
            "]]>\n",
            "<noscript>\n",
            "<script>function noScriptOnly() { return fake(); }</script>\n",
            "</noscript>\n",
            "<script>\n",
            "function malformed() { return unfinished(); }\n"
        );
        let parsed = extract_with_identities(&record, source.as_bytes());
        let symbols: Vec<_> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| (symbol.name.as_ref(), symbol.line))
            .collect();
        assert_eq!(
            symbols,
            [
                ("Guide", 2),
                ("hydrate", 16),
                ("classic", 30),
                ("legacyLanguage", 33),
            ]
        );
        let calls: Vec<_> = parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == crate::domain::facts::RefKind::Call)
            .map(|reference| (reference.name.as_str(), reference.line))
            .collect();
        assert_eq!(calls, [("render", 17), ("hydrate", 30), ("classic", 33)]);
        let function_lines: Vec<_> = parsed
            .facts
            .symbols
            .iter()
            .filter(|symbol| symbol.kind() == crate::domain::facts::SymKind::Fn)
            .map(|symbol| (symbol.name.as_ref(), symbol.line, symbol.end_line))
            .collect();
        assert_eq!(
            function_lines,
            [
                ("hydrate", 16, 18),
                ("classic", 30, 30),
                ("legacyLanguage", 33, 33),
            ]
        );
        let call_scopes: Vec<_> = parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == crate::domain::facts::RefKind::Call)
            .map(|reference| {
                (
                    reference.name.as_str(),
                    reference
                        .scope
                        .map(|index| parsed.facts.symbols[index as usize].name.as_ref()),
                )
            })
            .collect();
        assert_eq!(
            call_scopes,
            [
                ("render", Some("hydrate")),
                ("hydrate", Some("classic")),
                ("classic", Some("legacyLanguage")),
            ]
        );
        assert_eq!(parsed.identities.len(), parsed.facts.symbols.len());
        assert_eq!(parsed.identities[0].as_deref(), Some("Guide"));
        assert!(parsed.identities[1..].iter().all(Option::is_some));
        assert!(!parsed.incomplete);
        for (name, term) in [
            ("hydrate", "render"),
            ("classic", "hydrat"),
            ("legacyLanguage", "classic"),
        ] {
            assert!(
                parsed.facts.symbols.iter().any(|symbol| {
                    *symbol.name == *name
                        && symbol
                            .terms
                            .split_whitespace()
                            .any(|indexed| indexed == term)
                }),
                "{name} is missing body term {term}"
            );
        }
        assert!(!parsed.facts.terms.contains("render"));
        let facts = extract(&record, source.as_bytes());
        assert_eq!(facts.symbols, parsed.facts.symbols);
        assert_eq!(facts.refs, parsed.facts.refs);
    }

    #[cfg(feature = "lang-bash")]
    #[test]
    fn bats_calls_belong_to_named_tests_and_skip_literal_data() -> std::io::Result<()> {
        use crate::domain::facts::FLAG_TEST;

        let source = br#"load helper
helper() { echo ok; }
@test "title $(wrong) { not code }" {
  helper
  cat <<'DATA'
@test "not a test" {
`wrong`
}
DATA
  nested() { helper; }
  nested
}
  @test 'second' { run -1 helper; }
@test unquoted title { helper; }
helper
"#;
        let mut record = FileRecord {
            path: "test/case.bats".to_owned(),
            size: source.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Test,
            file_type: Some(FileType::Bash),
        };
        let parsed = extract_with_identities(&record, source);
        let facts = extract(&record, source);
        assert_eq!(parsed.facts.symbols, facts.symbols);
        assert_eq!(parsed.facts.refs, facts.refs);
        assert_eq!(facts.coverage, Coverage::Complete);
        let mut owners = Vec::new();
        for (index, symbol) in facts.symbols.iter().enumerate() {
            if symbol.flags & FLAG_TEST != 0 {
                let name = symbol.name.as_str();
                assert_eq!(parsed.identities[index].as_deref(), Some(name));
                assert_eq!(symbol.signature.as_str(), name);
                owners.push((name, symbol.line, symbol.end_line));
            }
        }
        let first = "@test title $(wrong) { not code }";
        assert_eq!(
            owners,
            [
                (first, 3, 12),
                ("@test second", 13, 13),
                ("@test unquoted title", 14, 14)
            ]
        );
        assert!(!facts.refs.iter().any(|r| r.name.as_str() == "wrong"));
        let sites: Vec<_> = facts
            .refs
            .iter()
            .filter(|r| r.name.as_str() == "helper")
            .map(|r| {
                let owner = r.scope.map(|i| facts.symbols[i as usize].name.as_str());
                assert!(source[r.byte as usize..].starts_with(b"helper"));
                (r.line, owner)
            })
            .collect();
        assert_eq!(
            sites,
            [
                (4, Some(first)),
                (10, Some("nested")),
                (14, Some("@test unquoted title")),
                (15, None),
                (13, Some("@test second"))
            ]
        );
        let assertions = r#"@test "Grüße" {
  [[ "$value" = *"expected"* ]]
  helper
  [[ "$value" =~ "literal"([^$'\n']+) ]]
  helper
  [ "$(count <<<"$value")" -eq 1 ]
  helper
  echo x >>"$out"
  helper
  cat <<'END'
bogus() {
  wrong
}
END
}
"#;
        record.size = assertions.len() as u64;
        let normal = extract(&record, assertions.as_bytes());
        let detailed = extract_with_identities(&record, assertions.as_bytes());
        for actual in [&normal, &detailed.facts] {
            assert_eq!(actual.symbols.len(), 1, "{:?}", actual.symbols);
            assert_eq!(actual.symbols[0].name.as_str(), "@test Grüße");
            assert!(!actual.refs.iter().any(|r| r.name.as_str() == "wrong"));
            let calls: Vec<_> = actual
                .refs
                .iter()
                .filter(|r| matches!(r.name.as_str(), "helper" | "count"))
                .map(|r| (r.line, r.scope))
                .collect();
            assert_eq!(
                calls,
                [
                    (3, Some(0)),
                    (5, Some(0)),
                    (6, Some(0)),
                    (7, Some(0)),
                    (9, Some(0))
                ]
            );
        }
        let forced = b"while getopts 'a' opt; do :; done\n@test 'fallback' { helper; }\n";
        record.size = forced.len() as u64;
        let fallback = extract_with_identities(&record, forced);
        let index = fallback
            .facts
            .symbols
            .iter()
            .position(|s| s.name.as_str() == "@test fallback")
            .ok_or_else(|| std::io::Error::other("missing Bats declaration after getopts"))?;
        assert_eq!(
            fallback.identities[index].as_deref(),
            Some("@test fallback")
        );
        assert!(
            fallback
                .facts
                .refs
                .iter()
                .any(|r| r.name.as_str() == "helper" && r.scope == Some(index as u32))
        );
        assert!(
            fallback
                .facts
                .symbols
                .iter()
                .any(|s| s.name.as_str() == "-a")
        );
        let truncated = b"# @test comment { helper; }\ncat <<'TEXT'\nbogus() {\n  wrong\n}\nTEXT\n@test 'open' {\n  helper\n";
        record.size = truncated.len() as u64;
        let broken = extract_with_identities(&record, truncated);
        assert!(broken.incomplete || broken.facts.coverage != Coverage::Complete);
        assert!(
            broken
                .facts
                .symbols
                .iter()
                .all(|s| s.name.as_str() == "@test open")
        );
        assert!(
            !broken
                .facts
                .refs
                .iter()
                .any(|r| matches!(r.name.as_str(), "@t" | "wrong"))
        );
        assert!(broken.identities.iter().all(Option::is_none));
        record.size = source.len() as u64;
        record.path = "case.sh".to_owned();
        record.role = Role::Src;
        let plain = extract(&record, source);
        assert!(plain.symbols.iter().all(|s| s.flags & FLAG_TEST == 0));
        Ok(())
    }

    #[cfg(feature = "lang-bash")]
    #[test]
    fn bash_getopts_options_have_stable_diff_identities_and_exact_trap_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::domain::facts::{RefKind, SymKind};

        let source = include_bytes!("../../tests/fixtures/languages/bash/scripts/options.sh");
        let record = FileRecord {
            path: "src/options.sh".to_owned(),
            size: source.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Src,
            file_type: Some(FileType::Bash),
        };
        let parsed = extract_with_identities(&record, source);
        assert!(!parsed.incomplete);
        assert_eq!(parsed.identities.len(), parsed.facts.symbols.len());

        let options: Vec<_> = parsed
            .facts
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| symbol.kind() == SymKind::Option)
            .map(|(index, symbol)| {
                let identity = parsed
                    .identities
                    .get(index)
                    .and_then(Option::as_deref)
                    .ok_or("Bash option has no diff identity")?;
                Ok((symbol.name.as_ref(), symbol.signature.as_ref(), identity))
            })
            .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
        assert_eq!(
            options,
            [
                ("-a", "arg=none;case=16", "arg=none;handler=explicit"),
                (
                    "-b",
                    "arg=required;case=17",
                    "arg=required;handler=explicit"
                ),
                ("-c", "arg=none;case=18", "arg=none;handler=explicit"),
                ("-d", "arg=none;case=*:21", "arg=none;handler=fallback"),
                ("-z", "arg=none;case=none", "arg=none;handler=none"),
                ("-x", "arg=none;case=*:36", "arg=none;handler=fallback"),
                ("-y", "arg=none;case=*:36", "arg=none;handler=fallback"),
                (
                    "-m",
                    "arg=none;case=ambiguous",
                    "arg=none;handler=ambiguous"
                ),
                (
                    "-n",
                    "arg=none;case=ambiguous",
                    "arg=none;handler=ambiguous"
                ),
            ]
        );
        let trap_calls: Vec<_> = parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call && reference.name == "cleanup")
            .map(|reference| reference.line)
            .collect();
        // `trap - EXIT` and `trap -p EXIT` below them call nothing.
        assert_eq!(trap_calls, [8, 9, 10, 11]);
        assert!(!parsed.facts.refs.iter().any(|reference| {
            reference.kind == RefKind::Call
                && ["EXIT", "INT", "TERM", "HUP"].contains(&reference.name.as_str())
        }));
        assert!(
            !parsed
                .facts
                .refs
                .iter()
                .any(|reference| reference.kind == RefKind::Call && reference.name == "getopts")
        );
        assert!(!parsed.facts.refs.iter().any(|reference| {
            reference.kind == RefKind::Call
                && reference.name == "on_verbose"
                && reference.line == 11
        }));
        Ok(())
    }
}
