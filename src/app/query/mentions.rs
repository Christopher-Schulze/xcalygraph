//! What the text of the project says about the candidates of `audit`. The graph has no edge for a
//! type position, a template, a call by a string or an image in a page, but the name stands
//! there. One pass over the indexed files answers for all candidates.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::Index;
use crate::domain::facts::SymKind;
use crate::domain::filetype::FileType;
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
    let mut assets: HashMap<String, Vec<&'a str>> = HashMap::new();
    let mut spaced: Vec<&'a str> = Vec::new();
    for &path in &wanted.assets {
        let name = last(path);
        if name.contains(' ') {
            spaced.push(path);
        }
        assets.entry(unscaled(name)).or_default().push(path);
    }
    if candidates.is_empty() && assets.is_empty() && wanted.settings.is_empty() {
        return Named::default();
    }
    let mut declared: HashSet<(&str, u32, &str)> = HashSet::new();
    // `def other(_hidden): return _hidden`: the parameter, not the function of that name.
    let mut parameters: HashMap<(&str, &str), Vec<(u32, u32)>> = HashMap::new();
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
    let one_file = |path: &str, role: Role, file_type: Option<FileType>| -> Named<'a> {
        let mut found = Named::default();
        let content = read_source(&root.join(path)).unwrap_or_default();
        if content.len() > MAX_TEXT || content.iter().take(1024).any(|&byte| byte == 0) {
            return found;
        }
        let text = String::from_utf8_lossy(&content);
        if !assets.is_empty() {
            images(path, &text, &assets, &mut found.assets);
            found.assets.extend(
                spaced
                    .iter()
                    .copied()
                    .filter(|asset| text.contains(last(asset))),
            );
        }
        if !matches!(
            role,
            Role::Src | Role::Test | Role::Config | Role::Manifest | Role::Other
        ) {
            return found;
        }
        let markup = !file_type.is_some_and(FileType::is_code)
            || matches!(
                file_type,
                Some(FileType::Html | FileType::Vue | FileType::Svelte)
            );
        for (line, code) in code_lines(&text, hash_starts_comment(file_type)) {
            let words = code.split(|ch: char| {
                !(ch.is_alphanumeric() || matches!(ch, '_' | '$') || markup && ch == '-')
            });
            for word in words.filter(|word| !word.is_empty()) {
                if let Some(&setting) = wanted.settings.get(word)
                    && sets(code, word)
                {
                    found.settings.insert(setting);
                }
                // `<c-related-code-tabs>`
                let word = word.strip_prefix("c-").unwrap_or(word);
                let Some(named) = candidates.get(word) else {
                    continue;
                };
                if declared.contains(&(path, line, word)) {
                    continue;
                }
                let functions = parameters.get(&(path, word));
                let hidden = functions.is_some_and(|functions| {
                    let inside = |&(from, to): &(u32, u32)| (from..=to).contains(&line);
                    functions.iter().any(inside)
                });
                // `impl Idle {` adds to the type.
                let start = code.trim_start();
                let adds = start.starts_with("impl") || start.starts_with("extension ");
                let uses = named.iter().filter(|one| {
                    let other = if one.is_type { adds } else { hidden };
                    !other && one.is_used_at(path, line, markup)
                });
                found.symbols.extend(uses.map(|one| one.node));
            }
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
    let mut found: HashMap<String, Vec<Candidate<'_>>> = HashMap::new();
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

/// Marks the images whose path or name stands in the text. Of several with one name the folder in
/// front or the folder of the text decides.
fn images<'a>(
    path: &str,
    text: &str,
    assets: &HashMap<String, Vec<&'a str>>,
    found: &mut HashSet<&'a str>,
) {
    let parts = text.split(|ch: char| {
        !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '@' | '+' | '~'))
    });
    for part in parts {
        let part = part.trim_end_matches('.');
        let name = last(part);
        if !name.contains('.') {
            continue;
        }
        let Some(same) = assets.get(name) else {
            continue;
        };
        // One name, or the scales of one image in its folder.
        if same.iter().all(|asset| folder(asset) == folder(same[0])) {
            found.extend(same);
            continue;
        }
        let parent = last(folder(part));
        let by_parent = same
            .iter()
            .filter(|asset| !matches!(parent, "" | "." | "..") && last(folder(asset)) == parent);
        let before = found.len();
        found.extend(by_parent);
        if found.len() == before {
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
        if let Some((front, rest)) = code.split_once("/*")
            // `'src/*.ts'` opens no comment.
            && (front.is_empty() || front.ends_with([' ', '\t', ';', '{', ',', '(']))
            && !rest.contains("*/")
        {
            block = true;
            code = front;
        }
        for sign in [" // ", " -- "] {
            code = code.split_once(sign).map_or(code, |(front, _)| front);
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
