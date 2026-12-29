//! Query commands over the mapped derived index (`docs/documentation.md`, Query semantics).

pub mod audit;
mod copies;
mod creation;
mod evidence;
#[cfg(any(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-swift",
    feature = "lang-zig"
))]
pub mod fields;
pub mod find;
pub mod impact;
mod local;
pub mod map;
mod mentions;
pub mod names;
pub mod output;
pub mod path;
mod release;
pub mod show;

#[cfg(test)]
mod benchmark;

use std::borrow::Cow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::app::error::AppError;
use crate::cli::Options;
use crate::domain::facts::{Coverage, FLAG_GENERATED, FLAG_TEST, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::role::Role;

use crate::infra::store::derived::{Derived, EdgeRecord, FileRecord, SymbolRecord};
use output::{Value, Writer};

/// Restrictions shared by every query command (`-p`, `-l`, `-k`, `--exact`, `--no-tests`).
pub struct Filter {
    paths: Option<Gitignore>,
    /// Whether `paths` name a file, per file of the first index asked about, and where the files
    /// of that index lie: a scan asks for each symbol.
    named: OnceLock<(usize, Vec<AtomicU8>)>,
    langs: Vec<FileType>,
    kinds: Vec<SymKind>,
    pub exact: bool,
    no_tests: bool,
}

/// FileType discriminants are one-based. Share a slot across languages with common bindings.
const FAMILY_SLOTS: usize = crate::domain::filetype::ALL.len() + 1;

/// A negative occupies one indivisible line. With test evidence only coverage can add a note.
pub(super) fn write_inbound_note(
    index: &Index,
    filter: &Filter,
    writer: &mut Writer,
    nodes: impl Iterator<Item = u32>,
    has_tests: bool,
) {
    if !has_tests && writer.is_full() {
        writer.skip(1);
        return;
    }
    if let Some(note) = inbound_note(index, filter, nodes, has_tests) {
        writer.line(
            &note,
            &[("t", Value::Str("note")), ("name", Value::Str(&note))],
        );
    }
}

/// One notice line of its own.
pub fn notice(text: &str, json: bool) -> String {
    let mut writer = Writer::new(json, text.len() + 64);
    let text = format!("! {text}");
    writer.line(
        &text,
        &[("t", Value::Str("note")), ("name", Value::Str(&text))],
    );
    writer.finish()
}

/// An environment variable is no symbol; where it is defined, read and defaulted answers for it.
pub fn setting(
    index: &Index,
    filter: &Filter,
    root: &std::path::Path,
    name: &str,
    json: bool,
    budget: usize,
) -> Option<String> {
    let mut sites: Vec<_> = index
        .derived
        .envs()
        .iter()
        .filter(|env| index.string(env.name) == name && filter.includes(index, env.node))
        .map(|env| (crate::domain::graph::is_env_read(env.source), env))
        .collect();
    if sites.is_empty() {
        return None;
    }
    sites.sort_by_key(|(read, env)| (*read, index.path_of(env.node), env.line));
    let mut writer = Writer::new(json, budget);
    writer.read_sources(root);
    evidence::write_bundles(index, filter, &mut writer, name, &[]);
    for (read, env) in sites {
        let path = index.path_of(env.node);
        // The code of a read tells its default. The value of a definition can be a secret.
        let text = if read {
            let line = (env.line as usize).saturating_sub(1);
            let source = writer.source(path).and_then(|text| text.lines().nth(line));
            crate::domain::facts::clip_space(source.unwrap_or_default().trim(), 120)
        } else {
            String::new()
        };
        let suffix = if text.is_empty() {
            String::new()
        } else {
            format!(" {text}")
        };
        writer.location_line(
            &format!("{} {name}", if read { "e" } else { "w" }),
            path,
            env.line,
            &suffix,
            &[
                ("t", Value::Str("env")),
                ("rel", Value::Str(if read { "env" } else { "env_write" })),
                ("name", Value::Str(name)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(env.line))),
                ("text", Value::Str(&text)),
            ],
        );
    }
    let answer = writer.finish();
    (!answer.is_empty()).then_some(answer)
}

/// The lines that close an answer with what nobody asked for and the budget they leave to the
/// answer itself. `! same line:` names further declarations on a cited line, so a copied
/// `path:line` never stands silently for another symbol than the one it was printed for.
/// `! same code:` names the copies of a target, which an edit would miss (`root` reads them).
pub fn closing_notes(
    index: &Index,
    filter: &Filter,
    root: Option<&std::path::Path>,
    names: &[String],
    nodes: &[u32],
    json: bool,
    budget: usize,
) -> (String, usize) {
    let on_line = names
        .iter()
        .zip(nodes)
        .flat_map(|(name, &node)| names::others_on_line(index, name, node))
        .collect();
    let mut writer = Writer::new(json, budget / 2);
    write_places(&mut writer, "same line", on_line, 0);
    let ends = names
        .iter()
        .filter_map(|name| names::behind_the_end(index, name))
        .collect();
    write_places(&mut writer, "last line", ends, 0);
    if let Some(root) = root {
        write_copies(index, filter, root, &mut writer, nodes, 0);
    }
    let notes = writer.finish();
    let rest = budget.saturating_sub(notes.len().div_ceil(output::BYTES_PER_TOKEN));
    (notes, rest)
}

/// `! same code: path:line`, the copies of `nodes` that are not among them.
fn write_copies(
    index: &Index,
    filter: &Filter,
    root: &std::path::Path,
    writer: &mut Writer,
    nodes: &[u32],
    indent: usize,
) {
    let copied = nodes
        .iter()
        .flat_map(|&node| copies::of(index, root, node))
        .filter(|&copy| !nodes.contains(&copy) && filter.includes(index, copy))
        .map(|copy| place(index, copy))
        .collect();
    write_places(writer, "same code", copied, indent);
}

/// Whether a file stands in a folder of benchmarks, examples or samples.
fn is_beside_the_code(path: &str) -> bool {
    let mut folders = path.split('/').rev().skip(1);
    folders.any(|folder| {
        matches!(
            folder.to_ascii_lowercase().as_str(),
            "bench"
                | "benches"
                | "benchmark"
                | "benchmarks"
                | "demo"
                | "demos"
                | "example"
                | "examples"
                | "sample"
                | "samples"
        )
    })
}

/// `void Run()` of `[Obsolete("Use Go")] void Run()` and `@Override void Run()`;
/// `[Symbol.iterator]()` and `@interface Row` have none.
fn without_attributes(signature: &str) -> &str {
    let mut text = signature;
    while let Some(rest) = annotation_end(text).map(|end| &text[end..]) {
        text = rest;
    }
    while text.starts_with('[') {
        let mut depth = 0_usize;
        let end = text.char_indices().find_map(|(at, ch)| {
            match ch {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(at + 1)
        });
        let rest = end.map_or("", |end| &text[end..]);
        let declared = rest.strip_prefix(' ').unwrap_or("");
        if !declared.starts_with(|ch: char| ch.is_alphabetic() || ch == '[') {
            break;
        }
        text = declared;
    }
    text
}

/// Where the declaration behind `@Named("a") ` starts.
fn annotation_end(text: &str) -> Option<usize> {
    let name = text.strip_prefix('@')?;
    let end = name.find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')))?;
    if !name.starts_with(char::is_uppercase) && &name[..end] != "override" {
        return None;
    }
    let mut at = 1 + end;
    if text[at..].starts_with('(') {
        let mut depth = 0_usize;
        at += text[at..].char_indices().find_map(|(at, ch)| {
            match ch {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(at + 1)
        })?;
    }
    let behind = text[at..].strip_prefix(' ')?;
    (!behind.is_empty()).then_some(at + 1)
}

fn place(index: &Index, node: u32) -> String {
    format!("{}:{}", index.path_of(node), index.line_of(node))
}

fn write_places(writer: &mut Writer, label: &str, mut places: Vec<String>, indent: usize) {
    const SHOWN: usize = 4;
    if places.is_empty() {
        return;
    }
    let left_out = places.len().saturating_sub(SHOWN);
    places.truncate(SHOWN);
    let mut text = format!("! {label}: {}", places.join(" "));
    if left_out > 0 {
        text.push_str(&format!(" +{left_out}"));
    }
    writer.line(
        &format!("{}{text}", "  ".repeat(indent)),
        &[("t", Value::Str("note")), ("name", Value::Str(&text))],
    );
}

/// Closes a truncated answer of `render(all, budget)` with the flags and the size that show the
/// rest: `+22 more: --all -b 640`. Without them the reader could only guess a larger budget, and
/// a section cap would stay.
pub fn with_rest(
    json: bool,
    budget: usize,
    all: bool,
    render: impl Fn(bool, usize) -> String,
) -> String {
    /// Tokens of the longest ending.
    const ENDING: usize = 12;
    let answer = render(all, budget);
    let cut = |line: &str| {
        let count = line.strip_prefix('+').map(|rest| {
            let digits = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
            digits.len() < rest.len() && (digits.is_empty() || digits.starts_with(" more"))
        });
        count == Some(true) || line.starts_with("{\"t\":\"more\"")
    };
    if budget < 4 * ENDING || !answer.lines().any(cut) {
        return answer;
    }
    let whole = render(true, usize::MAX / output::BYTES_PER_TOKEN);
    // Room for the ending of that answer too: its use sites can still follow the card.
    let size = whole.len().div_ceil(output::BYTES_PER_TOKEN) + 2 * ENDING;
    let close = |answer: &str| {
        let body = answer.strip_suffix('\n').unwrap_or(answer);
        let last = body.lines().next_back().unwrap_or_default();
        match (json, cut(last)) {
            (false, true) => format!("{body}: --all -b {size}\n"),
            (false, false) => format!("{body}\n+more: --all -b {size}\n"),
            (true, true) => {
                let open = body.strip_suffix('}').unwrap_or(body);
                format!("{open},\"all\":{size}}}\n")
            }
            (true, false) => format!("{body}\n{{\"t\":\"more\",\"all\":{size}}}\n"),
        }
    };
    let closed = close(&answer);
    if closed.len() <= budget * output::BYTES_PER_TOKEN {
        return closed;
    }
    let closed = close(&render(all, budget - ENDING));
    if closed.len() <= budget * output::BYTES_PER_TOKEN {
        closed
    } else {
        answer
    }
}

/// The members of a type and of the types nested in it, sorted. Whoever uses one uses the type.
pub(super) fn members_within(index: &Index, owner: u32) -> Vec<u32> {
    let is_type =
        |node: u32| matches!(index.node(node), Node::Symbol(symbol) if symbol.kind().is_type());
    let mut found: Vec<u32> = Vec::new();
    if !is_type(owner) {
        // A link into a section uses the document as well.
        return index.headings_within(owner);
    }
    let mut seen: std::collections::HashSet<u32> = index.derived.interface_parts(owner).collect();
    let mut open: Vec<u32> = seen.iter().copied().collect();
    while let Some(node) = open.pop() {
        for member in index.derived.members(node) {
            if seen.insert(member) {
                found.push(member);
                if is_type(member) {
                    open.push(member);
                }
            }
        }
    }
    found.sort_unstable();
    found
}

/// Check every physical declaration. Parsing cannot prove the absence of dynamic dispatch.
fn inbound_note(
    index: &Index,
    filter: &Filter,
    nodes: impl Iterator<Item = u32>,
    has_tests: bool,
) -> Option<String> {
    let mut families = [false; FAMILY_SLOTS];
    let mut unknown_language = false;
    let mut exported = false;
    let mut ambiguous = None;
    let nodes: std::collections::BTreeSet<u32> = nodes.collect();
    for &node in &nodes {
        match index.file_of(node).file_type() {
            Some(language) => families[language.family() as usize] = true,
            None => unknown_language = true,
        }
        if has_tests {
            continue;
        }
        // Uses among the targets themselves, such as recursion, are no use by others.
        let used = |edge: &EdgeRecord| !nodes.contains(&edge.node);
        let created = creation::of(index, node).is_some_and(|creation| {
            creation.classes.iter().any(|&class| {
                let mut incoming = index.derived.incoming(class).iter();
                incoming.any(|edge| creation::CREATING.contains(&edge.kind()))
            }) || !creation.chained.is_empty()
        });
        if created || index.derived.incoming(node).iter().any(used) {
            return Some("! incoming edges omitted, absence unproven".to_owned());
        }
        if let Node::Symbol(symbol) = index.node(node) {
            exported |= symbol.exported != 0;
            let name = index.string(symbol.name);
            if ambiguous.is_none() && index.derived.is_ambiguous_name(name) {
                ambiguous = Some(name);
            }
        }
    }
    let scope = (!unknown_language).then_some(&families);
    let coverage = coverage_note(index, filter, Coverage::ParseErrors, scope);
    if has_tests || coverage.is_some() {
        return coverage;
    }
    if let Some(name) = ambiguous {
        return Some(format!(
            "! unresolved references named {name}, absence unproven"
        ));
    }
    let boundary = if exported {
        "runtime and external"
    } else {
        "runtime"
    };
    Some(format!(
        "! no indexed incoming edges, {boundary} use unknown"
    ))
}

/// One bounded line naming the files, among those passing `filter` and at least `minimum` severe,
/// that were not fully analyzed, most severe first. Restrict a multi-target answer to the
/// union of the relevant language families in a single pass.
pub(super) fn coverage_note(
    index: &Index,
    filter: &Filter,
    minimum: Coverage,
    families: Option<&[bool; FAMILY_SLOTS]>,
) -> Option<String> {
    coverage_among(index, minimum, |file| {
        // `map` tells all that is not read.
        (minimum > Coverage::ParseErrors || !is_built_copy(index, file))
            && filter.file(index, file)
            && families.is_none_or(|scope| {
                let kind = file.file_type();
                kind.is_some_and(|kind| scope[kind.family() as usize])
            })
    })
}

/// [`coverage_note`] for the files that `counts` lets pass.
fn coverage_among(
    index: &Index,
    minimum: Coverage,
    counts: impl Fn(&FileRecord) -> bool,
) -> Option<String> {
    const SHOWN_PATHS: usize = 3;
    let mut total = 0usize;
    let mut incomplete = Vec::new();
    for file in index.derived.files() {
        if !counts(file) {
            continue;
        }
        total += 1;
        // Minified and oversized code is kept by path only.
        let coverage = if matches!(file.role(), Role::Other | Role::Large)
            && file.file_type().is_some_and(FileType::is_code)
        {
            Coverage::NotParsed
        } else {
            file.coverage()
        };
        if coverage >= minimum.max(Coverage::ParseErrors) {
            let unsupported = coverage == Coverage::NoGrammar
                && file.file_type().is_some_and(|kind| !kind.is_code());
            incomplete.push((coverage, index.string(file.path), unsupported));
        }
    }
    if incomplete.is_empty() {
        return None;
    }
    incomplete.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    let mut classes: Vec<(&str, usize)> = Vec::new();
    for &(coverage, _, unsupported) in &incomplete {
        let label = if unsupported {
            "unsupported syntax"
        } else {
            coverage.label()
        };
        match classes.iter_mut().find(|(class, _)| *class == label) {
            Some((_, count)) => *count += 1,
            None => classes.push((label, 1)),
        }
    }
    let classes = classes
        .iter()
        .map(|(class, count)| format!("{count} {class}"))
        .collect::<Vec<_>>()
        .join(", ");
    let paths = incomplete
        .iter()
        .take(SHOWN_PATHS)
        .map(|(_, path, _)| *path)
        .collect::<Vec<_>>()
        .join(" ");
    let more = incomplete.len().saturating_sub(SHOWN_PATHS);
    let more = if more > 0 {
        format!(" +{more}")
    } else {
        String::new()
    };
    Some(format!(
        "! coverage: {} of {total} files incomplete ({classes}): {paths}{more}; absence unproven",
        incomplete.len()
    ))
}

/// Whether a file calls itself the shortened copy of another one: `jquery.min.js` hides no name
/// that anybody asks for. A bundle of another name can be all there is.
fn is_built_copy(index: &Index, file: &FileRecord) -> bool {
    file.role() == Role::Other && index.string(file.path).contains(".min.")
}

/// An empty lookup may have missed facts even in a partially parsed file. Where there is code, a
/// name is looked for in code: a workflow that does not parse hides none.
pub fn lookup_coverage(index: &Index, filter: &Filter) -> Option<String> {
    let is_code = |file: &FileRecord| file.file_type().is_some_and(FileType::is_code);
    let files = index.derived.files();
    let has_code = files
        .iter()
        .any(|file| is_code(file) && filter.file(index, file));
    coverage_among(index, Coverage::ParseErrors, |file| {
        filter.file(index, file) && !is_built_copy(index, file) && (!has_code || is_code(file))
    })
}

impl Filter {
    pub fn new(options: &Options) -> Result<Self, AppError> {
        let paths = if options.paths.is_empty() {
            None
        } else {
            let mut builder = GitignoreBuilder::new("");
            for glob in &options.paths {
                builder.add_line(None, glob).map_err(|error| {
                    AppError::Invalid(format!("invalid --path '{glob}': {error}"))
                })?;
            }
            Some(
                builder
                    .build()
                    .map_err(|error| AppError::Invalid(format!("invalid --path: {error}")))?,
            )
        };
        Ok(Self {
            paths,
            named: OnceLock::new(),
            langs: options.langs.clone(),
            kinds: options.kinds.clone(),
            exact: options.exact,
            no_tests: options.no_tests,
        })
    }

    /// File rules for a path absent from the index (a file deleted since REV).
    pub fn removed_file(&self, path: &str, file_type: Option<FileType>, role: Role) -> bool {
        if self.no_tests && matches!(role, Role::Test | Role::Gen | Role::Fixture) {
            return false;
        }
        if !self.langs.is_empty()
            && !file_type.is_some_and(|file_type| self.langs.contains(&file_type))
        {
            return false;
        }
        match &self.paths {
            Some(paths) => paths.matched_path_or_any_parents(path, false).is_ignore(),
            None => true,
        }
    }

    /// Symbol rules for a definition parsed from a revision rather than the current index.
    pub fn removed_symbol(&self, kind: SymKind, flags: u8) -> bool {
        (!self.no_tests || flags & (FLAG_TEST | FLAG_GENERATED) == 0)
            && (self.kinds.is_empty() || self.kinds.contains(&kind))
    }

    pub fn file(&self, index: &Index, file: &FileRecord) -> bool {
        if self.no_tests && matches!(file.role(), Role::Test | Role::Gen | Role::Fixture) {
            return false;
        }
        if !self.langs.is_empty()
            && !file
                .file_type()
                .is_some_and(|file_type| self.langs.contains(&file_type))
        {
            return false;
        }
        let Some(paths) = &self.paths else {
            return true;
        };
        let named = || {
            let path = index.string(file.path);
            paths.matched_path_or_any_parents(path, false).is_ignore()
        };
        const UNKNOWN: u8 = 0;
        const NO: u8 = 1;
        const YES: u8 = 2;
        let files = index.derived.files();
        let place = files.as_ptr() as usize;
        let (known, answers) = self.named.get_or_init(|| {
            let answers = files.iter().map(|_| AtomicU8::new(UNKNOWN));
            (place, answers.collect())
        });
        let Some(answer) = files
            .element_offset(file)
            .filter(|_| *known == place)
            .and_then(|at| answers.get(at))
        else {
            return named();
        };
        match answer.load(Ordering::Relaxed) {
            UNKNOWN => {
                let found = named();
                answer.store(if found { YES } else { NO }, Ordering::Relaxed);
                found
            }
            found => found == YES,
        }
    }

    pub fn symbol(&self, index: &Index, symbol: &SymbolRecord) -> bool {
        if self.no_tests && symbol.flags & (FLAG_TEST | FLAG_GENERATED) != 0 {
            return false;
        }
        if !self.kinds.is_empty() && !self.kinds.contains(&symbol.kind()) {
            return false;
        }
        index
            .derived
            .files()
            .get(symbol.file as usize)
            .is_some_and(|file| self.file(index, file))
    }

    /// Whether a node passes the filter: symbols by symbol rules, files by file rules and only
    /// when no kind filter is set.
    pub fn node(&self, index: &Index, node: u32) -> bool {
        match index.node(node) {
            Node::Symbol(symbol) => self.symbol(index, symbol),
            Node::File(file) => self.kinds.is_empty() && self.file(index, file),
        }
    }

    /// Whether a node may appear in an answer or on a path: symbols by symbol rules, files by
    /// file rules. Unlike `node`, a kind filter does not exclude files, so a file NAME, a
    /// file-level fact or an import hop stays usable under `-k`.
    pub fn includes(&self, index: &Index, node: u32) -> bool {
        match index.node(node) {
            Node::Symbol(symbol) => self.symbol(index, symbol),
            Node::File(file) => self.file(index, file),
        }
    }

    pub fn edge(&self, edge: &EdgeRecord) -> bool {
        !self.exact || edge.is_exact()
    }
}

pub enum Node<'a> {
    Symbol(&'a SymbolRecord),
    File(&'a FileRecord),
}

/// The opened index.
pub struct Index {
    pub derived: Derived,
}

/// What a benchmark or sample counts beside the code that it uses.
const SIDE_WEIGHT: f32 = 0.6;

/// Share of the role weight a document section keeps in search.
const SECTION_WEIGHT: f32 = 0.5;

impl Index {
    pub fn string(&self, id: u32) -> &str {
        self.derived.string(id)
    }

    pub fn symbol_count(&self) -> u32 {
        self.derived.symbol_count() as u32
    }

    pub fn node(&self, node: u32) -> Node<'_> {
        match self.derived.symbol_at(node as usize) {
            Some(symbol) => Node::Symbol(symbol),
            None => Node::File(
                &self.derived.files()[(node as usize - self.derived.symbol_count())
                    .min(self.derived.files().len().saturating_sub(1))],
            ),
        }
    }

    /// Index of the file a node belongs to.
    pub fn file_index_of(&self, node: u32) -> u32 {
        match self.node(node) {
            Node::Symbol(symbol) => symbol.file,
            Node::File(_) => node - self.symbol_count(),
        }
    }

    pub fn file_of(&self, node: u32) -> &FileRecord {
        match self.node(node) {
            Node::Symbol(symbol) => &self.derived.files()[symbol.file as usize],
            Node::File(file) => file,
        }
    }

    pub fn path_of(&self, node: u32) -> &str {
        self.string(self.file_of(node).path)
    }

    /// Role weight of a node's file.
    pub fn role_weight(&self, node: u32) -> f32 {
        let file = self.file_of(node);
        let weight = file.role().weight();
        // Adapters of a benchmark and samples repeat the names of the code that they use.
        let weight = if is_beside_the_code(self.string(file.path)) {
            weight * SIDE_WEIGHT
        } else {
            weight
        };
        match self.node(node) {
            Node::Symbol(symbol) if symbol.flags & FLAG_TEST != 0 => {
                weight.min(Role::Test.weight())
            }
            // Section text matches many more words than a declaration: it must not push code down
            // when code answers the question.
            Node::Symbol(symbol) if symbol.kind() == SymKind::Heading => weight * SECTION_WEIGHT,
            _ => weight,
        }
    }

    /// Short display name: qualified name of a symbol, path of a file.
    pub fn label(&self, node: u32) -> Cow<'_, str> {
        match self.node(node) {
            Node::Symbol(symbol) => self.qualified(symbol),
            Node::File(file) => Cow::Borrowed(self.string(file.path)),
        }
    }

    /// Name for a text line that also prints the symbol's `path:line`: that handle identifies it,
    /// so the module part of the qualified name only repeats the path (`Store.Get`).
    pub fn short_label(&self, node: u32) -> Cow<'_, str> {
        let Node::Symbol(symbol) = self.node(node) else {
            return self.label(node);
        };
        if let Some(section) = self.section_of(node) {
            return Cow::Owned(format!("{} in {section}", self.string(symbol.name)));
        }
        let module = self
            .derived
            .modules()
            .get(self.file_of(node).module as usize)
            .map_or("", |module| self.string(module.name));
        let qualified = self.qualified(symbol);
        match qualified.strip_prefix(module) {
            Some(rest) if !module.is_empty() => {
                // One separator: `:T:-ROW` of a copybook starts with a colon itself.
                let rest = rest
                    .strip_prefix("::")
                    .or_else(|| rest.strip_prefix(['.', ':', '/', '\\']))
                    .unwrap_or(rest);
                if rest.is_empty() {
                    qualified
                } else {
                    Cow::Owned(rest.to_owned())
                }
            }
            _ => qualified,
        }
    }

    /// Headings inside a document or below a heading, in line order.
    pub fn headings_within(&self, node: u32) -> Vec<u32> {
        let lines = match self.node(node) {
            Node::Symbol(symbol) if symbol.kind() == SymKind::Heading => {
                symbol.line + 1..=symbol.end_line
            }
            Node::Symbol(_) => return Vec::new(),
            Node::File(_) => 1..=u32::MAX,
        };
        let file = self.file_of(node);
        let mut found: Vec<u32> = (file.first_symbol..file.first_symbol + file.symbol_count)
            .filter(|&other| {
                self.derived.symbol_at(other as usize).is_some_and(|other| {
                    other.kind() == SymKind::Heading && lines.contains(&other.line)
                })
            })
            .collect();
        found.sort_by_key(|&heading| self.line_of(heading));
        found
    }

    /// Headings around a heading, outermost first.
    pub fn sections(&self, node: u32) -> Vec<&str> {
        let mut names = Vec::new();
        let mut node = node;
        while let Node::Symbol(symbol) = self.node(node) {
            names.push(self.string(symbol.name));
            if symbol.parent == u32::MAX {
                break;
            }
            node = symbol.parent;
        }
        names.reverse();
        names.pop();
        names
    }

    /// The outer section that tells a heading from its namesakes in the same document: `Limits`
    /// of an obsolete version is another requirement than `Limits` of the current one.
    pub fn section_of(&self, node: u32) -> Option<Cow<'_, str>> {
        self.outer_section(node).map(plain_title)
    }

    fn outer_section(&self, node: u32) -> Option<&str> {
        let Node::Symbol(symbol) = self.node(node) else {
            return None;
        };
        if symbol.kind() != SymKind::Heading || symbol.parent == u32::MAX {
            return None;
        }
        let name = self.string(symbol.name);
        let file = self.file_of(node);
        let own = self.sections(node);
        let others: Vec<Vec<&str>> = (file.first_symbol..file.first_symbol + file.symbol_count)
            .filter(|&other| other != node)
            .filter(|&other| {
                self.derived.symbol_at(other as usize).is_some_and(|other| {
                    other.kind() == SymKind::Heading && self.string(other.name) == name
                })
            })
            .map(|other| self.sections(other))
            .collect();
        let apart = (0..own.len())
            .find(|&at| others.iter().any(|other| other.get(at) != own.get(at)))
            .map(|at| own[at]);
        // Without a namesake only the validity of the text matters.
        apart.or_else(|| own.into_iter().find(|name| limits_validity(name)))
    }

    /// Qualified name of a symbol: its stored prefix and its name.
    pub fn qualified(&self, symbol: &SymbolRecord) -> Cow<'_, str> {
        let prefix = self.string(symbol.prefix);
        let name = self.string(symbol.name);
        match (symbol.whole != 0, prefix.is_empty()) {
            (true, _) => Cow::Borrowed(prefix),
            (false, true) => Cow::Borrowed(name),
            (false, false) => Cow::Owned(format!("{prefix}{name}")),
        }
    }

    pub fn line_of(&self, node: u32) -> u32 {
        match self.node(node) {
            Node::Symbol(symbol) => symbol.line,
            Node::File(_) => 1,
        }
    }

    /// Signature, else name: the one-line form of a symbol. The attributes of C# in front of it
    /// stand on its card alone.
    pub fn summary(&self, symbol: &SymbolRecord) -> &str {
        let signature = without_attributes(self.string(symbol.signature));
        if signature.is_empty() {
            self.string(symbol.name)
        } else {
            signature
        }
    }

    /// One symbol as a grouped text line and JSON record.
    pub fn write_symbol(&self, writer: &mut Writer, node: u32, score: Option<f32>) -> bool {
        self.write_listed(writer, node, score, self.section_of(node))
    }

    /// [`Self::write_symbol`] with the section that a list around it does not show already.
    pub fn write_listed(
        &self,
        writer: &mut Writer,
        node: u32,
        score: Option<f32>,
        section: Option<Cow<'_, str>>,
    ) -> bool {
        let Node::Symbol(symbol) = self.node(node) else {
            let path = self.path_of(node);
            let mut record = vec![("t", Value::Str("file")), ("path", Value::Str(path))];
            if let Some(score) = score {
                record.push(("score", Value::Float(score)));
            }
            return writer.file(path, &record);
        };
        let path = self.path_of(node);
        let summary = self.summary(symbol);
        // The signature carries the kind; symbols without one show kind and name.
        let text = if let Some(section) = &section {
            format!("{} heading {summary} in {section}", symbol.line)
        } else if self.string(symbol.signature).is_empty() {
            format!("{} {} {}", symbol.line, symbol.kind().id(), summary)
        } else {
            format!("{} {}", symbol.line, summary)
        };
        let qualified = self.qualified(symbol);
        let mut record = vec![
            ("t", Value::Str("sym")),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(symbol.line))),
            ("end", Value::Int(u64::from(symbol.end_line))),
            ("kind", Value::Str(symbol.kind().id())),
            ("name", Value::Str(&qualified)),
            ("sig", Value::Str(self.string(symbol.signature))),
            (
                "section",
                Value::Str(section.as_deref().unwrap_or_default()),
            ),
        ];
        if let Some(score) = score {
            record.push(("score", Value::Float(score)));
        }
        writer.item(Some(path), &text, &record)
    }

    /// Line and name of a further hit, without its signature: that is one `show path:line` away.
    /// `None` for a file, which its path names.
    pub fn name_line(&self, node: u32) -> Option<(u32, Cow<'_, str>)> {
        let Node::Symbol(symbol) = self.node(node) else {
            return None;
        };
        let name = self.string(symbol.name);
        let name = if name.is_empty() {
            self.summary(symbol)
        } else {
            name
        };
        let name = match self.section_of(node) {
            Some(section) => Cow::Owned(format!("{name} in {section}")),
            None => Cow::Borrowed(name),
        };
        Some((symbol.line, name))
    }
}

/// A section title that says for which version or how long its text holds.
fn limits_validity(title: &str) -> bool {
    title
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '.'))
        .any(|word| {
            let word = word.to_ascii_lowercase();
            let number = word.strip_prefix('v').unwrap_or(&word);
            let release = number.contains('.')
                && number
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
            release
                || word.starts_with("deprecat")
                || matches!(
                    word.as_str(),
                    "version" | "obsolete" | "legacy" | "superseded" | "unreleased" | "removed"
                )
                || word.len() > 1
                    && word.starts_with('v')
                    && word[1..].bytes().all(|b| b.is_ascii_digit())
        })
}

/// `[1.19.0](https://...)` as `1.19.0`.
fn plain_title(title: &str) -> Cow<'_, str> {
    match title.split_once("](") {
        Some((text, rest)) => {
            let rest = rest.split_once(')').map_or("", |(_, rest)| rest);
            Cow::Owned(format!("{}{rest}", text.replacen('[', "", 1)))
        }
        None => Cow::Borrowed(title),
    }
}

/// Opens the derived index or reports a corrupt index as a runtime error.
pub fn open(store: &crate::infra::store::Store) -> Result<Index, AppError> {
    let container = store
        .read_container("derived", crate::infra::store::container::Kind::Image)
        .map_err(|error| match error {
            crate::infra::store::container::OpenError::Io(error) => {
                AppError::IndexIo("index unreadable".to_owned(), error)
            }
            error => AppError::Invalid(format!(
                "index unreadable ({error}); run 'silphscope index'"
            )),
        })?;
    let derived = Derived::open(container)
        .ok_or_else(|| AppError::Invalid("index corrupt; run 'silphscope index'".to_owned()))?;
    Ok(Index { derived })
}
