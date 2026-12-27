//! What the text of the project says about the candidates of `audit`. The graph has no edge for a
//! type position, a template, a call by a string or an image in a page, but the name stands
//! there. One pass over the indexed files answers for all candidates.

use std::collections::BTreeSet;
use std::path::Path;

use super::Index;
use crate::domain::facts::SymKind;
use crate::domain::filetype::FileType;
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::role::Role;
use crate::infra::scan::read_source;

/// Larger files are data, not text that somebody wrote.
const MAX_TEXT: usize = 4 * 1024 * 1024;

pub(super) struct Wanted<'a> {
    /// Not exported: named in its own file, its folder or in markup.
    pub private: Vec<u32>,
    /// Exported: named in any other file.
    pub exported: Vec<u32>,
    /// Paths of images and other files.
    pub assets: Vec<&'a str>,
    /// Settings that are read and nowhere defined.
    pub settings: BTreeSet<&'a str>,
}

#[derive(Default)]
pub(super) struct Named<'a> {
    pub symbols: HashSet<u32>,
    pub assets: HashSet<&'a str>,
    /// Settings that a script, a test or a build sets.
    pub settings: HashSet<&'a str>,
}

struct Candidate<'a> {
    node: u32,
    path: &'a str,
    private: bool,
    /// Lines of the symbol and its members.
    own: Vec<(u32, u32)>,
    is_type: bool,
}

pub(super) fn named<'a>(index: &'a Index, root: &Path, wanted: &Wanted<'a>) -> Named<'a> {
    use rayon::prelude::*;
    let candidates = candidates(index, wanted);
    let mut assets: HashMap<String, Vec<&'a str>> = HashMap::default();
    let mut spaced: Vec<&'a str> = Vec::new();
    // A filtered or already referenced sibling still disambiguates a literal path.
    for &path in &wanted.assets {
        let name = last(path);
        assets.entry(unscaled(name)).or_default();
        if name.contains(' ') {
            spaced.push(path);
        }
    }
    if !assets.is_empty() {
        for file in index
            .derived
            .files()
            .iter()
            .filter(|file| file.role() == Role::Asset)
        {
            let path = index.string(file.path);
            let name = last(path);
            let group = if name.contains(".scale-") || name.contains(".targetsize-") {
                assets.get_mut(&unscaled(name))
            } else {
                assets.get_mut(name)
            };
            if let Some(group) = group {
                group.push(path);
            }
        }
    }
    let icons = blade_icons(index, root, &wanted.assets);
    if candidates.is_empty() && assets.is_empty() && wanted.settings.is_empty() {
        return Named::default();
    }
    let mut declared: HashSet<(&str, u32, &str)> = HashSet::default();
    // `def other(_hidden): return _hidden`: the parameter, not the function of that name.
    let mut parameters: HashMap<(&str, &str), Vec<(u32, u32)>> = HashMap::default();
    for (id, symbol) in index.derived.symbols_iter().enumerate() {
        let name = index.string(symbol.name);
        if candidates.contains_key(name) {
            declared.insert((index.path_of(id as u32), symbol.line, name));
        }
        if !matches!(symbol.kind(), SymKind::Fn | SymKind::Method) {
            continue;
        }
        let signature = index.string(symbol.signature);
        let given = signature.split_once('(').map_or("", |(_, given)| given);
        for word in given.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')) {
            let is_function = |all: &Vec<Candidate<'_>>| all.iter().any(|one| !one.is_type);
            if candidates.get(word).is_some_and(is_function) {
                parameters
                    .entry((index.path_of(id as u32), word))
                    .or_default()
                    .push((symbol.line, symbol.end_line));
            }
        }
    }
    crate::infra::alloc_stats::stage("mentions-setup");
    let lengths = candidates
        .keys()
        .map(String::len)
        .chain(wanted.settings.iter().map(|name| name.len()))
        .fold(0u64, |set, length| set | 1 << length.min(63));
    let endings: HashSet<&str> = assets
        .keys()
        .filter_map(|name| name.rsplit_once('.'))
        .map(|(_, ending)| ending)
        .collect();
    let spaced: Vec<_> = spaced
        .into_iter()
        .map(|asset| (memchr::memmem::Finder::new(last(asset)), asset))
        .collect();
    let one_file = |path: &str, role: Role, file_type: Option<FileType>| -> Named<'a> {
        let mut found = Named::default();
        let content = read_source(&root.join(path)).unwrap_or_default();
        if content.len() > MAX_TEXT || content.iter().take(1024).any(|&byte| byte == 0) {
            return found;
        }
        let text = String::from_utf8_lossy(&content);
        if !assets.is_empty() {
            images(path, &text, &assets, &endings, &mut found.assets);
            if !icons.is_empty() && path.ends_with(".blade.php") {
                blade_mentions(&text, &icons, &mut found.assets);
            }
            found.assets.extend(
                spaced
                    .iter()
                    .filter(|(name, _)| name.find(text.as_bytes()).is_some())
                    .map(|&(_, asset)| asset),
            );
        }
        if file_type == Some(FileType::Markdown) && !wanted.exported.is_empty() {
            documented_calls(&text, &candidates, &mut found.symbols);
            return found;
        }
        if !matches!(
            role,
            Role::Src | Role::Test | Role::Gen | Role::Config | Role::Manifest | Role::Other
        ) {
            return found;
        }
        let markup = !file_type.is_some_and(FileType::is_code)
            || matches!(
                file_type,
                Some(FileType::Html | FileType::Vue | FileType::Svelte)
            );
        for (line, code) in code_lines(&text, hash_starts_comment(file_type)) {
            for_each_word(code, markup, |word| {
                // Few lengths and a hash for the rest: most words of a project are no candidate.
                let bare = word.strip_prefix("c-").unwrap_or(word);
                if (1 << word.len().min(63) | 1 << bare.len().min(63)) & lengths == 0 {
                    return;
                }
                if let Some(&setting) = wanted.settings.get(word)
                    && sets(code, word)
                {
                    found.settings.insert(setting);
                }
                // `<c-related-code-tabs>`
                let word = bare;
                let Some(named) = candidates.get(word) else {
                    return;
                };
                if declared.contains(&(path, line, word)) {
                    return;
                }
                let functions = parameters.get(&(path, word));
                let hidden = functions.is_some_and(|functions| {
                    let inside = |&(from, to): &(u32, u32)| (from..=to).contains(&line);
                    functions.iter().any(inside)
                });
                // `impl Idle {` adds to the type.
                let start = code.trim_start();
                let adds = start.starts_with("impl") || start.starts_with("extension ");
                // Swift source folders can share a module. A call through a metatype may
                // reach an extension in another folder even without a resolved edge.
                let at = word.as_ptr() as usize - code.as_ptr() as usize;
                let swift_call = file_type == Some(FileType::Swift)
                    && code[..at].ends_with('.')
                    && code[at + word.len()..].trim_start().starts_with('(');
                let uses = named.iter().filter(|one| {
                    let other = if one.is_type { adds } else { hidden };
                    let qualified = swift_call && one.path.ends_with(".swift") && !one.is_type;
                    !other && one.is_used_at(path, line, markup || qualified)
                });
                found.symbols.extend(uses.map(|one| one.node));
            });
        }
        found
    };
    index
        .derived
        .files()
        .par_iter()
        .filter(|file| {
            !matches!(
                file.role(),
                Role::Asset | Role::Sensitive | Role::Large | Role::Binary
            )
        })
        .map(|file| one_file(index.string(file.path), file.role(), file.file_type()))
        .reduce(Named::default, |mut all, one| {
            all.symbols.extend(one.symbols);
            all.assets.extend(one.assets);
            all.settings.extend(one.settings);
            all
        })
}

fn documented_calls(
    text: &str,
    candidates: &HashMap<String, Vec<Candidate<'_>>>,
    found: &mut HashSet<u32>,
) {
    // A documented call is contrary evidence for an unused export, even
    // though the example is not an executable caller in the graph.
    let mut fence = None;
    for line in text.lines().map(str::trim_start) {
        if let Some(marker) = fence {
            if line.starts_with(marker) {
                fence = None;
                continue;
            }
        } else {
            if line.starts_with("```") || line.starts_with("~~~") {
                fence = Some(&line[..3]);
            }
            continue;
        }
        if line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        for (at, _) in line.match_indices('(') {
            let name = line[..at]
                .trim_end()
                .rsplit(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')))
                .next()
                .unwrap_or("");
            if let Some(matches) = candidates.get(name) {
                found.extend(
                    matches
                        .iter()
                        .filter(|one| !one.private)
                        .map(|one| one.node),
                );
            }
        }
    }
}

impl Candidate<'_> {
    fn is_used_at(&self, path: &str, line: u32, markup: bool) -> bool {
        if self.path == path {
            let inside = |&(from, to): &(u32, u32)| (from..=to).contains(&line);
            return self.private && !self.own.iter().any(inside);
        }
        !self.private || markup || folder(self.path) == folder(path)
    }
}

fn candidates<'a>(index: &'a Index, wanted: &Wanted<'a>) -> HashMap<String, Vec<Candidate<'a>>> {
    let mut found: HashMap<String, Vec<Candidate<'_>>> = HashMap::default();
    let private = wanted.private.iter().map(|&node| (node, true));
    let all = private.chain(wanted.exported.iter().map(|&node| (node, false)));
    for (node, private) in all {
        let Some(symbol) = index.derived.symbol_at(node as usize) else {
            continue;
        };
        let path = index.path_of(node);
        let own: Vec<(u32, u32)> = index
            .derived
            .members(node)
            .filter(|&member| index.path_of(member) == path)
            .filter_map(|member| index.derived.symbol_at(member as usize))
            .chain([symbol])
            .map(|symbol| (symbol.line, symbol.end_line))
            .collect();
        let name = index.string(symbol.name).trim_start_matches('#');
        let tag = Some(kebab(name)).filter(|tag| tag.contains('-'));
        for spelled in [name.to_owned()].into_iter().chain(tag) {
            found.entry(spelled).or_default().push(Candidate {
                node,
                path,
                private,
                own: own.clone(),
                is_type: symbol.kind().is_type(),
            });
        }
    }
    found
}

/// A literal Blade Icons set registers SVGs as prefixed components. The default set also
/// accepts the bare stem as an icon argument. Leave computed configurations unresolved.
fn blade_icons<'a>(index: &Index, root: &Path, paths: &[&'a str]) -> HashMap<String, &'a str> {
    let mut icons = HashMap::default();
    let config = "config/blade-icons.php";
    if !paths.iter().any(|path| path.ends_with(".svg"))
        || !index
            .derived
            .files()
            .iter()
            .any(|file| index.string(file.path) == config)
    {
        return icons;
    }
    let Ok(bytes) = read_source(&root.join(config)) else {
        return icons;
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut directory = None;
    let mut default = false;
    for (_, line) in code_lines(&text, true) {
        let Some((key, value)) = line.split_once("=>") else {
            continue;
        };
        let key = key.trim().trim_matches(['\'', '"']);
        let value = value.trim().trim_end_matches(',').trim();
        if value == "[" {
            default = key == "default";
            directory = None;
            continue;
        }
        let Some(value) = value
            .strip_prefix('\'')
            .and_then(|v| v.strip_suffix('\''))
            .or_else(|| value.strip_prefix('"').and_then(|v| v.strip_suffix('"')))
        else {
            continue;
        };
        if key == "path" {
            directory = Some(value.trim_end_matches('/'));
        } else if key == "prefix"
            && let Some(base) = directory.take()
        {
            for &path in paths {
                if folder(path) == base
                    && let Some(stem) = last(path).strip_suffix(".svg")
                {
                    icons.insert(format!("x-{value}-{stem}"), path);
                    if default {
                        icons.insert(stem.to_owned(), path);
                    }
                }
            }
        }
    }
    icons
}

fn blade_mentions<'a>(text: &str, icons: &HashMap<String, &'a str>, found: &mut HashSet<&'a str>) {
    for tag in text.split('<').skip(1) {
        if !tag.starts_with("x-") && !tag.starts_with("livewire:") {
            continue;
        }
        let Some((body, _)) = tag.split_once('>') else {
            continue;
        };
        let mut parts = body.trim_end_matches('/').split_whitespace();
        if let Some(path) = parts.next().and_then(|name| icons.get(name)) {
            found.insert(*path);
        }
        for part in parts {
            if let Some((key, value)) = part.split_once('=')
                && (key == "icon" || key.ends_with("Icon") || key.ends_with("-icon"))
                && let Some(path) = icons.get(value.trim_matches(['\'', '"']))
            {
                found.insert(*path);
            }
        }
    }
}

/// Marks the images whose path or name stands in the text. Of several with one name the folder in
/// front or the folder of the text decides.
fn images<'a>(
    path: &str,
    text: &str,
    assets: &HashMap<String, Vec<&'a str>>,
    endings: &HashSet<&str>,
    found: &mut HashSet<&'a str>,
) {
    let within =
        |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '@' | '+' | '~');
    // Every name ends with a dot and one of few endings, so only the dots are looked at.
    for dot in memchr::memchr_iter(b'.', text.as_bytes()) {
        let rest = &text[dot + 1..];
        let end = rest
            .find(|ch: char| !within(ch) || matches!(ch, '.' | '/'))
            .unwrap_or(rest.len());
        if !endings.contains(&rest[..end])
            || rest[end..].trim_start_matches('.').starts_with(within)
        {
            continue;
        }
        let start = text[..dot]
            .char_indices()
            .rev()
            .take_while(|&(_, ch)| within(ch))
            .last()
            .map_or(dot, |(at, _)| at);
        let part = &text[start..dot + 1 + end];
        let name = last(part);
        let Some(same) = assets.get(name) else {
            continue;
        };
        // One name, or the scales of one image in its folder.
        if part.strip_prefix('/') == Some(name)
            || same.iter().all(|asset| folder(asset) == folder(same[0]))
        {
            found.extend(same);
            continue;
        }
        let parent = last(folder(part));
        if !matches!(parent, "" | "." | "..") {
            found.extend(same.iter().filter(|asset| last(folder(asset)) == parent));
        } else {
            found.extend(same.iter().filter(|asset| folder(asset) == folder(path)));
        }
    }
}

/// `NAME=1`, `ENV["NAME"] = x`, `NAME: 1`, `"NAME" => 1`, `setenv("NAME", x)`
fn sets(code: &str, name: &str) -> bool {
    let Some(at) = code.find(name) else {
        return false;
    };
    let rest = code[at + name.len()..].trim_start_matches(['"', '\'', '`', ']', ')', ' ']);
    if rest.starts_with(':') && !rest.starts_with(":-") && !rest.starts_with("::") {
        return true;
    }
    if rest.starts_with('=') && !rest.starts_with("==") && !rest.starts_with("=~") {
        return true;
    }
    // `- name: KEY` of a container
    if matches!(code[..at].trim(), "- name:" | "name:") {
        return true;
    }
    // `export A B`, `read -r A B`
    let first = code.split_whitespace().next();
    if matches!(first, Some("export" | "read" | "declare" | "typeset")) {
        return true;
    }
    let front = code[..at].trim_end_matches(['"', '\'', '(', ' ', ':', '`']);
    let call = front
        .rsplit(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    call == "export"
        || call.starts_with("set")
        || call.starts_with("put")
        || call == "env" && front.ends_with(".env")
}

/// Whether the environment sets a name on its own: the system, a shell, a CI service or a
/// toolchain documents it.
pub(super) fn is_given(name: &str) -> bool {
    const NAMES: [&str; 58] = [
        "BASH",
        "JAVA_OPTS",
        "GRADLE_OPTS",
        "MAVEN_OPTS",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "PWD",
        "OLDPWD",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "LANGUAGE",
        "TERM",
        "COLORTERM",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "DISPLAY",
        "HOSTNAME",
        "OSTYPE",
        "MACHTYPE",
        "HOSTTYPE",
        "UID",
        "EUID",
        "IFS",
        "RANDOM",
        "LINENO",
        "SECONDS",
        "COLUMNS",
        "LINES",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMFILES",
        "SYSTEMROOT",
        "USERPROFILE",
        "COMSPEC",
        "WINDIR",
        "CI",
        "NODE_ENV",
        "TEST",
        "JAVA_HOME",
        "NOT_CRAN",
        "TEST_TMPDIR",
        "SOURCE_DATE_EPOCH",
        "NO_COLOR",
        "FORCE_COLOR",
        "SSL_CERT_DIR",
        "SSL_CERT_FILE",
    ];
    const FAMILIES: [&str; 23] = [
        "AWS_",
        "LC_",
        "XDG_",
        "SSH_",
        "SUDO_",
        "BASH_",
        "ZSH_",
        "COMP_",
        "GITHUB_",
        "RUNNER_",
        "GITLAB_",
        "CI_",
        "CARGO_",
        "RUST",
        "npm_",
        "GOPATH",
        "GOROOT",
        "GOOS",
        "GOARCH",
        "PYTHON",
        "VIRTUAL_ENV",
        "CROSS_",
        "GEM_",
    ];
    NAMES.contains(&name) || FAMILIES.iter().any(|start| name.starts_with(start))
}

fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// `SmallTile.png` of `SmallTile.scale-200.png`: a manifest names it without the variant
fn unscaled(name: &str) -> String {
    let variant = |part: &&str| {
        !["scale-", "targetsize-"]
            .iter()
            .any(|start| part.starts_with(start))
    };
    name.split('.')
        .filter(variant)
        .collect::<Vec<_>>()
        .join(".")
}

/// `related-code-tabs` of `relatedCodeTabs`: how a tag names a component
fn kebab(name: &str) -> String {
    let mut found = String::new();
    for ch in name.chars() {
        if ch.is_uppercase() && !found.is_empty() {
            found.push('-');
        }
        found.extend(ch.to_lowercase());
    }
    found
}

fn hash_starts_comment(file_type: Option<FileType>) -> bool {
    !matches!(
        file_type,
        Some(
            FileType::C
                | FileType::Cpp
                | FileType::ObjC
                | FileType::CSharp
                | FileType::Css
                | FileType::JavaScript
                | FileType::TypeScript
                | FileType::Rust
                | FileType::Swift
        )
    )
}

/// Lines with their comments cut off; `hash`: whether `#` starts one.
/// Runs of letters, digits, `_` and `$`, in markup with `-`.
fn for_each_word<'t>(code: &'t str, markup: bool, mut emit: impl FnMut(&'t str)) {
    if !code.is_ascii() {
        let words = code.split(|ch: char| {
            !(ch.is_alphanumeric() || matches!(ch, '_' | '$') || markup && ch == '-')
        });
        words.filter(|word| !word.is_empty()).for_each(emit);
        return;
    }
    let part = |byte: u8| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || markup && byte == b'-'
    };
    let mut start = None;
    for (at, &byte) in code.as_bytes().iter().enumerate() {
        match (part(byte), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                emit(&code[from..at]);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        emit(&code[from..]);
    }
}

fn code_lines(text: &str, hash: bool) -> impl Iterator<Item = (u32, &str)> {
    let mut block = false;
    text.lines().enumerate().filter_map(move |(index, line)| {
        let mut code = line;
        if block {
            code = code.split_once("*/")?.1;
            block = false;
        }
        let start = code.trim_start();
        let comment = ["//", "--", "* ", ";;"]
            .iter()
            .any(|sign| start.starts_with(sign));
        if comment || hash && start.starts_with('#') {
            return None;
        }
        // Most lines hold neither sign, and one byte search is cheaper than two of a pair.
        let slash = memchr::memchr(b'/', code.as_bytes()).is_some();
        if slash
            && let Some((front, rest)) = code.split_once("/*")
            // `'src/*.ts'` opens no comment.
            && (front.is_empty() || front.ends_with([' ', '\t', ';', '{', ',', '(']))
            && !rest.contains("*/")
        {
            block = true;
            code = front;
        }
        if slash {
            code = code.split_once(" // ").map_or(code, |(front, _)| front);
        }
        if memchr::memchr(b'-', code.as_bytes()).is_some() {
            code = code.split_once(" -- ").map_or(code, |(front, _)| front);
        }
        if hash {
            code = code.split_once(" # ").map_or(code, |(front, _)| front);
        }
        Some((index as u32 + 1, code))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_are_no_code() {
        let text = "a // b\n/* c\n d */ e\n# f\n'x/*.ts' g\n * h";
        let code: Vec<(u32, String)> = code_lines(text, true)
            .map(|(line, code)| (line, code.trim().to_owned()))
            .collect();
        let expected = [(1, "a"), (2, ""), (3, "e"), (5, "'x/*.ts' g")];
        assert_eq!(code, expected.map(|(line, code)| (line, code.to_owned())));
    }

    #[test]
    fn a_setting_is_set_or_read() {
        for (code, expected) in [
            ("KEY=1 run", true),
            ("export KEY", true),
            ("read -r A KEY", true),
            ("ENV['KEY'] = x", true),
            ("  KEY: 1", true),
            ("  - name: KEY", true),
            ("t.Setenv(\"KEY\", x)", true),
            ("System.put_env(\"KEY\", x)", true),
            ("os.getenv(\"KEY\")", false),
            ("if ENV['KEY'] == 'x'", false),
            ("echo ${KEY:-x}", false),
        ] {
            assert_eq!(sets(code, "KEY"), expected, "{code}");
        }
    }
}
