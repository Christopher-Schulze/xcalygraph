//! TypeScript and JavaScript module rules (`docs/documentation.md`, Languages): relative specifiers with
//! extension and index probing, `tsconfig.json` and `jsconfig.json` `paths` and `baseUrl`,
//! workspace packages from `package.json`, the SvelteKit `$lib` alias, external packages
//! otherwise.

use super::{Ids, NONE};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;

use super::modules::parent_dir;
use super::{Imports, Index, Target};
use crate::domain::facts::{
    Facts, MODULE_VALUE, Manifest, SourceIdentityKind, SymKind, TypeScriptProjectConfig,
};
use crate::domain::filetype::FileType;
use crate::domain::role;
use crate::extract::manifest::{is_deno_config, is_project_config};

/// Extensions a specifier may omit or name with a `.js` stand-in.
const STRIP: [&str; 14] = [
    ".d.ts", ".tsx", ".ts", ".mts", ".cts", ".jsx", ".js", ".mjs", ".cjs", ".vue", ".svelte",
    ".astro", ".json", ".node",
];

/// Runtime files have physical module identities. TypeScript implementation/declaration
/// grouping retains its separately verified pairing contract.
pub fn module_key(path: &str) -> String {
    let path = if [".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts"]
        .iter()
        .any(|extension| path.ends_with(extension))
    {
        path
    } else {
        strip_extension(path)
    };
    format!("js:{path}")
}

pub fn strip_extension(path: &str) -> &str {
    STRIP
        .iter()
        .find_map(|extension| path.strip_suffix(extension))
        .unwrap_or(path)
}

/// Path aliases and workspace packages, computed once per resolution.
#[derive(Debug, Default)]
pub struct JsTables {
    /// Direct default-object exports, keyed by runtime file and exposed name.
    default_objects: HashMap<u32, HashMap<Name, Name>>,
    /// Project config by root-relative path.
    configs: HashMap<String, JsConfig>,
    /// Directory -> `tsconfig.json`, else `jsconfig.json` of that directory.
    config_of_dir: HashMap<String, String>,
    /// Directories holding a `svelte.config.*`.
    svelte_dirs: HashSet<String>,
    /// (package name, root-relative entry as declared, package directory).
    packages: Vec<(String, String, String)>,
    /// Files of `exports` by package name and of `imports` by `#` and package directory.
    exports: HashMap<String, Vec<JsExport>>,
    /// Potential remappings of a Deno invocation from each ancestor directory.
    deno_maps: HashMap<String, DenoMap>,
    /// `owner.key` -> assigned local name, by file; empty after two different assignments.
    member_values: HashMap<u32, HashMap<String, Name>>,
    /// Namespaces every file sees without an import, as (file, symbol of the file) by name.
    global_namespaces: HashMap<Name, Vec<(u32, u32)>>,
}

#[derive(Debug, Default)]
struct DenoMap {
    unknown: bool,
    /// Names and what they lead to.
    keys: Vec<(String, String)>,
}

/// One project config with its `extends` chain applied.
#[derive(Debug, Default, Clone)]
struct JsConfig {
    aliases: Vec<JsAlias>,
    /// Root-relative `baseUrl`.
    base_dir: Option<String>,
    references: Vec<String>,
    references_complete: bool,
    scope: Option<(String, TypeScriptProjectConfig)>,
}

/// A `paths` entry: `prefix*suffix`, or the exact name without a star, and its targets in order.
#[derive(Debug, Clone, PartialEq, Eq)]
struct JsAlias {
    prefix: String,
    suffix: String,
    wildcard: bool,
    targets: Vec<String>,
    unproven_target: bool,
}

impl JsAlias {
    fn matched<'a>(&self, spec: &'a str) -> Option<&'a str> {
        if !self.wildcard {
            return (spec == self.prefix).then_some("");
        }
        spec.strip_prefix(self.prefix.as_str())?
            .strip_suffix(self.suffix.as_str())
    }
}

/// One file behind an `exports` or `imports` key of a package.
#[derive(Debug)]
struct JsExport {
    alias: JsAlias,
    /// `import`, `require`, `types` or empty.
    condition: String,
}

/// The source of a build output that the tree does not hold: `dist/esm/node.js` is built from
/// `src/node.ts`.
fn source_of_output(package_dir: &str, target: &str) -> Option<String> {
    let rest = target.strip_prefix("./")?;
    let (output, rest) = rest.split_once('/')?;
    if !matches!(output, "dist" | "build" | "lib" | "out") {
        return None;
    }
    let rest = ["esm/", "cjs/", "types/"]
        .iter()
        .find_map(|format| rest.strip_prefix(format))
        .unwrap_or(rest);
    let stem = [".d.ts", ".d.mts", ".d.cts"]
        .iter()
        .find_map(|extension| rest.strip_suffix(extension))
        .unwrap_or_else(|| strip_extension(rest));
    normalize_in_root(package_dir, &format!("src/{stem}"))
}

impl JsTables {
    fn add_exports(&mut self, package: &str, dir: &str, entries: &[String]) {
        for entry in entries {
            let Some((key, condition, target)) = entry
                .split_once('|')
                .and_then(|(key, rest)| rest.split_once('=').map(|(on, path)| (key, on, path)))
                .filter(|(_, _, target)| target.starts_with("./"))
            else {
                continue;
            };
            let (owner, spec) = match key.strip_prefix('.') {
                Some(subpath) => (package.to_owned(), format!("{package}{subpath}")),
                None => (format!("#{dir}"), key.to_owned()),
            };
            let (prefix, suffix, wildcard) = match spec.split_once('*') {
                Some((prefix, suffix)) => (prefix.to_owned(), suffix.to_owned(), true),
                None => (spec, String::new(), false),
            };
            let targets = normalize_in_root(dir, target)
                .into_iter()
                .chain(source_of_output(dir, target))
                .collect();
            self.exports.entry(owner).or_default().push(JsExport {
                alias: JsAlias {
                    prefix,
                    suffix,
                    wildcard,
                    targets,
                    unproven_target: false,
                },
                condition: condition.to_owned(),
            });
        }
    }

    /// The files `spec` means by the `exports` of its package or the `imports` of the package
    /// around `path`: the exact key, else the longest pattern.
    fn export_bases(&self, path: &str, spec: &str, require: bool, bases: &mut Vec<String>) {
        let exports = if spec.starts_with('#') {
            let mut dir = parent_dir(path);
            loop {
                match self.exports.get(&format!("#{dir}")) {
                    None if !dir.is_empty() => dir = parent_dir(dir),
                    found => break found,
                }
            }
        } else {
            self.exports.get(&package_name(spec))
        };
        let matching = exports
            .into_iter()
            .flatten()
            .filter_map(|export| Some((export, export.alias.matched(spec)?)));
        let rank = |alias: &JsAlias| (!alias.wildcard, alias.prefix.len());
        let Some(best) = matching
            .clone()
            .map(|(export, _)| rank(&export.alias))
            .max()
        else {
            return;
        };
        let hidden = if require { "import" } else { "require" };
        let mut found: Vec<(bool, usize, String)> = Vec::new();
        for (export, star) in matching {
            if rank(&export.alias) == best && export.condition != hidden {
                let targets = export.alias.targets.iter().enumerate();
                found.extend(targets.map(|(built, target)| {
                    let types = export.condition == "types";
                    (types, built, target.replacen('*', star, 1))
                }));
            }
        }
        // A present file wins over the source of a missing one, code over its declarations.
        found.sort_by_key(|(types, built, _)| (*built, *types));
        bases.extend(found.into_iter().map(|(_, _, target)| target));
    }
}

/// What one config file declares before `extends`.
#[derive(Debug, Default, Clone)]
struct RawConfig {
    dir: String,
    extends: Vec<String>,
    references: Vec<String>,
    /// Target templates; `None` without a `paths` key.
    paths: Option<Vec<(String, Vec<String>)>>,
    /// Directory of the config that declared `paths`.
    paths_dir: String,
    base_url: Option<String>,
    files: Option<Vec<String>>,
    include: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
}

/// `extends` and `references` name a file, or a directory or stem of one; package configs outside
/// the tree have no entry here.
fn config_path(
    raw: &HashMap<String, RawConfig>,
    files: &[crate::domain::corpus::FileRecord],
    surfaces: &[Option<super::surface::Surface<'_>>],
    dir: &str,
    target: &str,
) -> Option<String> {
    if !target.starts_with('.') {
        return None;
    }
    let joined = normalize_in_root(dir, target)?;
    [
        joined.clone(),
        format!("{joined}.json"),
        join(&joined, "tsconfig.json"),
    ]
    .into_iter()
    .find(|path| raw.contains_key(path) || empty_json_config(files, surfaces, path))
}

fn empty_json_config(
    files: &[crate::domain::corpus::FileRecord],
    surfaces: &[Option<super::surface::Surface<'_>>],
    path: &str,
) -> bool {
    let Ok(index) = files.binary_search_by(|file| file.path.as_str().cmp(path)) else {
        return false;
    };
    let file = &files[index];
    file.role == role::Role::Config
        && file.file_type == Some(FileType::Json)
        && surfaces[index]
            .as_ref()
            .and_then(|surface| surface.manifest.as_ref())
            .is_some_and(|manifest| manifest.project_links.is_empty())
}

fn effective(
    raw: &HashMap<String, RawConfig>,
    files: &[crate::domain::corpus::FileRecord],
    surfaces: &[Option<super::surface::Surface<'_>>],
    path: &str,
    seen: &mut Vec<String>,
) -> Option<RawConfig> {
    if seen.iter().any(|visited| visited == path) {
        return None;
    }
    seen.push(path.to_owned());
    let empty;
    let own = if let Some(own) = raw.get(path) {
        own
    } else if empty_json_config(files, surfaces, path) {
        empty = RawConfig {
            dir: parent_dir(path).to_owned(),
            ..RawConfig::default()
        };
        &empty
    } else {
        return None;
    };
    let mut merged = RawConfig {
        dir: own.dir.clone(),
        extends: own.extends.clone(),
        references: own.references.clone(),
        ..RawConfig::default()
    };
    // Later `extends` entries override earlier ones, the config itself overrides them all.
    // Relative values stay relative to the config that declares them.
    let mut layers = Vec::with_capacity(own.extends.len() + 1);
    for target in &own.extends {
        let parent = config_path(raw, files, surfaces, &own.dir, target)?;
        layers.push(effective(raw, files, surfaces, &parent, seen)?);
    }
    let mut rooted = own.clone();
    rooted.paths_dir.clone_from(&own.dir);
    rooted.base_url = match &own.base_url {
        Some(base) => Some(normalize_in_root(&own.dir, base)?),
        None => None,
    };
    layers.push(rooted);
    for layer in layers {
        if layer.paths.is_some() {
            merged.paths.clone_from(&layer.paths);
            merged.paths_dir.clone_from(&layer.paths_dir);
        }
        if let Some(base) = &layer.base_url {
            merged.base_url = Some(base.clone());
        }
        for (slot, value) in [
            (&mut merged.files, &layer.files),
            (&mut merged.include, &layer.include),
            (&mut merged.exclude, &layer.exclude),
        ] {
            if value.is_some() {
                slot.clone_from(value);
            }
        }
    }
    seen.pop();
    Some(merged)
}

fn raw_config(path: &str, manifest: &Manifest) -> RawConfig {
    let dir = parent_dir(path).to_owned();
    let candidate = manifest
        .project_links
        .iter()
        .any(|link| link == "project_candidate=v1");
    let mut config = RawConfig {
        dir,
        base_url: (!candidate)
            .then(|| manifest.source_roots.first().cloned())
            .flatten(),
        ..RawConfig::default()
    };
    let mut candidate_alias = None;
    for link in &manifest.project_links {
        let Some((key, value)) = link.split_once('=') else {
            continue;
        };
        match (key, value) {
            ("extends", _) => config.extends.push(value.to_owned()),
            ("reference", _) => config.references.push(value.to_owned()),
            ("has", "paths") => config.paths = Some(Vec::new()),
            ("has", "files") => config.files = Some(Vec::new()),
            ("has", "include") => config.include = Some(Vec::new()),
            ("has", "exclude") => config.exclude = Some(Vec::new()),
            ("file", _) => config.files.get_or_insert_default().push(value.to_owned()),
            ("include", _) => config
                .include
                .get_or_insert_default()
                .push(value.to_owned()),
            ("exclude", _) => config
                .exclude
                .get_or_insert_default()
                .push(value.to_owned()),
            ("candidate_base", _) if candidate => config.base_url = Some(value.to_owned()),
            ("candidate_alias", _) if candidate => candidate_alias = Some(value),
            ("candidate_target", _) if candidate => {
                if let (Some(alias), Some(paths)) = (candidate_alias.take(), &mut config.paths) {
                    match paths.iter_mut().find(|(name, _)| name == alias) {
                        Some((_, targets)) => targets.push(value.to_owned()),
                        None => paths.push((alias.to_owned(), vec![value.to_owned()])),
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(paths) = &mut config.paths {
        for entry in &manifest.include_dirs {
            let Some((alias, target)) = entry.split_once('=') else {
                continue;
            };
            match paths.iter_mut().find(|(name, _)| name == alias) {
                Some((_, targets)) => targets.push(target.to_owned()),
                None => paths.push((alias.to_owned(), vec![target.to_owned()])),
            }
        }
    }
    config
}

/// Physical files behind the existing module lookup, before declaration grouping.
struct JsImportTarget {
    value_file: u32,
    type_file: u32,
}

/// Namespaces of a `declare global` block, and those of a declaration file without imports and
/// exports.
fn global_namespaces(surface: &super::surface::Surface<'_>) -> Vec<(u32, Name)> {
    let namespaces = (0u32..)
        .zip(&surface.symbols)
        .filter(|(_, symbol)| symbol.kind() == SymKind::Mod && symbol.parent.is_none());
    let mut found: Vec<(u32, bool, Name)> = namespaces
        .map(|(local, symbol)| {
            let ambient = surface.source_identity(SourceIdentityKind::TypeScriptAmbient, local);
            (local, ambient == Some("global"), symbol.name)
        })
        .collect();
    let script = !found.is_empty()
        && surface.source_identity(SourceIdentityKind::TypeScriptModuleSyntax, 0)
            == Some("declaration")
        && surface
            .source_identity(SourceIdentityKind::TypeScriptComplexExports, 0)
            .is_none()
        && surface.imports.is_empty()
        && !surface
            .symbols
            .iter()
            .any(|symbol| symbol.parent.is_none() && symbol.exported);
    found.retain(|(_, global, _)| script || *global);
    found
        .into_iter()
        .map(|(local, _, name)| (local, name))
        .collect()
}

pub fn tables(
    files: &[crate::domain::corpus::FileRecord],
    surfaces: &[Option<super::surface::Surface<'_>>],
) -> JsTables {
    let mut tables = JsTables::default();
    let mut raw = HashMap::default();
    for (file, (record, surface)) in files.iter().zip(surfaces).enumerate() {
        if record.file_type == Some(FileType::JavaScript)
            && let Some(entries) = surface
                .as_ref()
                .and_then(|s| s.source_identity(SourceIdentityKind::JavaScriptDefaultObject, 0))
        {
            let properties = tables.default_objects.entry(file as u32).or_default();
            for entry in entries.split_terminator(',') {
                if let Some((key, value)) = entry.split_once(':') {
                    properties.insert(Name::new(key), Name::new(value));
                }
            }
        }
        if let Some(entries) = surface
            .as_ref()
            .and_then(|s| s.source_identity(SourceIdentityKind::JavaScriptMemberValues, 0))
        {
            let values = tables.member_values.entry(file as u32).or_default();
            for (member, value) in entries
                .split_terminator(',')
                .filter_map(|entry| entry.split_once(':'))
            {
                let value = Name::new(value);
                values
                    .entry(member.to_owned())
                    .and_modify(|known| {
                        if *known != value {
                            *known = Name::default();
                        }
                    })
                    .or_insert(value);
            }
        }
        if record.file_type == Some(FileType::TypeScript)
            && let Some(surface) = surface
        {
            for (local, name) in global_namespaces(surface) {
                let declared = tables.global_namespaces.entry(name).or_default();
                declared.push((file as u32, local));
            }
        }
        // SvelteKit's default `$lib` alias; the generated tsconfig declaring it is not checked in.
        let name = role::file_name(&record.path);
        if name.starts_with("svelte.config.") {
            tables
                .svelte_dirs
                .insert(parent_dir(&record.path).to_owned());
        }
        let dir = parent_dir(&record.path);
        if is_deno_config(name) {
            let map = tables.deno_maps.entry(dir.to_owned()).or_default();
            match surface
                .as_ref()
                .and_then(|surface| surface.manifest.as_ref())
            {
                Some(manifest)
                    if manifest
                        .project_links
                        .iter()
                        .any(|link| link == "deno_map=v1") =>
                {
                    for link in &manifest.project_links {
                        if link == "deno_unproven" {
                            map.unknown = true;
                        } else if let Some(key) = link.strip_prefix("deno_key=") {
                            let (key, target) = key.split_once('\t').unwrap_or((key, ""));
                            map.keys.push((key.to_owned(), target.to_owned()));
                        }
                    }
                }
                _ => map.unknown = true,
            }
        }
        if name == "tsconfig.json"
            || (name == "jsconfig.json" && !tables.config_of_dir.contains_key(dir))
        {
            tables
                .config_of_dir
                .insert(dir.to_owned(), record.path.clone());
        }
        let Some(manifest) = surface
            .as_ref()
            .and_then(|surface| surface.manifest.as_ref())
        else {
            continue;
        };
        if is_project_config(name)
            || manifest
                .project_links
                .iter()
                .any(|link| link == "project_candidate=v1")
        {
            raw.insert(record.path.clone(), raw_config(&record.path, manifest));
        }
        if name == "package.json"
            && let Some(package) = &manifest.module
        {
            let entry = manifest.source_roots.first().map_or_else(
                || join(dir, "src/index"),
                |main| normalize(&join(dir, main)),
            );
            tables
                .packages
                .push((package.clone(), entry, dir.to_owned()));
        }
        if name == "package.json" {
            let package = manifest.module.as_deref().unwrap_or_default();
            tables.add_exports(package, dir, &manifest.include_dirs);
        }
    }
    let mut pending: Vec<String> = raw
        .keys()
        .filter(|path| is_project_config(role::file_name(path)))
        .cloned()
        .collect();
    while let Some(path) = pending.pop() {
        if tables.configs.contains_key(&path) {
            continue;
        }
        let Some(config) = effective(&raw, files, surfaces, &path, &mut Vec::new()) else {
            continue;
        };
        let config = resolved(&raw, files, surfaces, &config);
        pending.extend(config.references.iter().cloned());
        tables.configs.insert(path, config);
    }
    tables
}

/// Targets of `paths` are relative to the `baseUrl` in effect, else to the config declaring them.
fn resolved(
    raw: &HashMap<String, RawConfig>,
    files: &[crate::domain::corpus::FileRecord],
    surfaces: &[Option<super::surface::Surface<'_>>],
    config: &RawConfig,
) -> JsConfig {
    let base = config.base_url.as_deref().unwrap_or(&config.paths_dir);
    let aliases = config
        .paths
        .iter()
        .flatten()
        .map(|(alias, targets)| {
            let (prefix, suffix, wildcard) = match alias.split_once('*') {
                Some((prefix, suffix)) => (prefix.to_owned(), suffix.to_owned(), true),
                None => (alias.clone(), String::new(), false),
            };
            let mut resolved_targets = Vec::with_capacity(targets.len());
            let mut unproven_target = false;
            for target in targets {
                let Some(target) = normalize_in_root(base, target) else {
                    unproven_target = true;
                    break;
                };
                resolved_targets.push(target);
            }
            JsAlias {
                prefix,
                suffix,
                wildcard,
                targets: resolved_targets,
                unproven_target,
            }
        })
        .collect();
    let references: Option<Vec<String>> = config
        .references
        .iter()
        .map(|target| config_path(raw, files, surfaces, &config.dir, target))
        .collect();
    let references_complete = references.is_some();
    JsConfig {
        aliases,
        base_dir: config.base_url.clone(),
        references: references.unwrap_or_default(),
        references_complete,
        scope: Some((
            config.dir.clone(),
            TypeScriptProjectConfig {
                files: config.files.clone(),
                include: config.include.clone(),
                exclude: config.exclude.clone(),
                out_dir: None,
                module_detection: None,
                module: None,
                jsx: None,
            },
        )),
    }
}

#[cfg(feature = "lang-typescript")]
fn project_holds(root: &str, scope: &TypeScriptProjectConfig, path: &str) -> bool {
    super::typescript::project_includes_file(root, scope, path) == Some(true)
}

#[cfg(not(feature = "lang-typescript"))]
fn project_holds(_: &str, _: &TypeScriptProjectConfig, _: &str) -> bool {
    false
}

impl JsTables {
    /// Deno chooses configuration from the invocation directory, which a file alone cannot prove.
    /// Any possible ancestor remapping makes a guessed target unsafe.
    fn deno_may_remap(&self, path: &str, spec: &str) -> bool {
        if self.deno_maps.is_empty() {
            return false;
        }
        let mut dir = parent_dir(path);
        loop {
            if self.deno_maps.get(dir).is_some_and(|map| {
                map.unknown
                    || map.keys.iter().any(|(key, target)| {
                        let named = key == spec
                            || (spec.starts_with('.') && key.starts_with(['.', '/']))
                            || spec.strip_prefix(key.as_str()).is_some_and(|suffix| {
                                key.ends_with('/') || suffix.starts_with('/')
                            });
                        named && !self.leads_to_own_package(path, spec, dir, target)
                    })
            }) {
                return true;
            }
            if dir.is_empty() {
                return false;
            }
            dir = parent_dir(dir);
        }
    }

    /// Whether a map of Deno in `dir` leads `spec` to the package around `path` itself: to its
    /// published form (`"hono": "jsr:@hono/hono@^4"`) or to a file that its `exports` name
    /// (`"axios": "../dist/esm/axios.js"`).
    fn leads_to_own_package(&self, path: &str, spec: &str, dir: &str, target: &str) -> bool {
        let package = package_name(spec);
        let mut around = self.packages.iter().filter(|(name, _, folder)| {
            let inside = path.strip_prefix(folder.as_str());
            *name == package && (folder.is_empty() || inside.is_some_and(|it| it.starts_with('/')))
        });
        let Some((_, _, folder)) = around.next() else {
            return false;
        };
        if let Some(published) = target
            .strip_prefix("jsr:")
            .or_else(|| target.strip_prefix("npm:"))
        {
            let published = package_name(published.trim_start_matches('/'));
            // The version stands behind the last `@`, a scope in front.
            let bare = published.rfind('@').filter(|&at| at > 0);
            let bare = bare.map_or(published.as_str(), |at| &published[..at]);
            return bare.rsplit('/').next() == package.rsplit('/').next();
        }
        let target = normalize(&join(dir, target));
        let exports = self.exports.get(&package).into_iter().flatten();
        folder.len() < target.len()
            && exports
                .flat_map(|export| &export.alias.targets)
                .any(|it| *it == target)
    }

    /// The config answering for `path`: the nearest ancestor config; with `references`, the
    /// referenced or own project that holds the file. `Ok(None)` means no config exists;
    /// `Err(())` means a project exists but its alias choice is not proven.
    fn config_for(&self, path: &str) -> Result<Option<&JsConfig>, ()> {
        let mut dir = parent_dir(path);
        let nearest = loop {
            if let Some(config) = self.config_of_dir.get(dir) {
                break self.configs.get(config).ok_or(())?;
            }
            if dir.is_empty() {
                return Ok(None);
            }
            dir = parent_dir(dir);
        };
        if !nearest.references_complete {
            return Err(());
        }
        if nearest.references.is_empty() {
            return Ok(Some(nearest));
        }
        if nearest.references.iter().any(|reference| {
            self.configs
                .get(reference)
                .is_none_or(|config| !config.references_complete || !config.references.is_empty())
        }) {
            return Err(());
        }
        let holds = |config: &&JsConfig| {
            config
                .scope
                .as_ref()
                .is_some_and(|(root, scope)| project_holds(root, scope, path))
        };
        let mut holding = nearest
            .references
            .iter()
            .filter_map(|reference| self.configs.get(reference))
            .chain(std::iter::once(nearest))
            .filter(holds);
        let Some(first) = holding.next() else {
            return Err(());
        };
        if holding.all(|other| other.aliases == first.aliases && other.base_dir == first.base_dir) {
            Ok(Some(first))
        } else {
            Err(())
        }
    }

    /// Candidate paths of a non-relative specifier, as `tsc` selects them: the exact alias, else the
    /// wildcard with the longest prefix, and then only its targets, in order. Without a match the
    /// `baseUrl` applies. Nothing leaves the config of the importing file.
    fn alias_bases(&self, path: &str, spec: &str, bases: &mut Vec<String>) -> bool {
        let selection = self.config_for(path);
        let unproven = selection.is_err();
        if unproven && !spec.starts_with("$lib/") {
            return true;
        }
        let config = selection.ok().flatten();
        let aliases = config.map_or(&[][..], |config| &config.aliases[..]);
        let chosen = aliases
            .iter()
            .find(|alias| !alias.wildcard && alias.matched(spec).is_some())
            .or_else(|| {
                aliases
                    .iter()
                    .filter(|alias| alias.wildcard && alias.matched(spec).is_some())
                    .max_by_key(|alias| alias.prefix.len())
            });
        if let Some(alias) = chosen {
            let star = alias.matched(spec).unwrap_or_default();
            for target in &alias.targets {
                let Some(target) = normalize_in_root("", &target.replacen('*', star, 1)) else {
                    return true;
                };
                bases.push(target);
            }
            return alias.unproven_target;
        }
        if let Some(rest) = spec.strip_prefix("$lib/") {
            let mut dir = parent_dir(path);
            loop {
                if self.svelte_dirs.contains(dir) {
                    bases.push(normalize(&join(&join(dir, "src/lib"), rest)));
                    return false;
                }
                if dir.is_empty() {
                    break;
                }
                dir = parent_dir(dir);
            }
        }
        if unproven {
            return true;
        }
        if let Some(base) = config.and_then(|config| config.base_dir.as_deref())
            && let Some(path) = normalize_in_root(base, spec)
        {
            bases.push(path);
        }
        false
    }
}

/// Re-exports followed one after the other.
const DEEPEST: usize = 8;

impl Index<'_> {
    /// A default object is a value, not the namespace of every local in the module.
    pub(super) fn js_default_member(
        &self,
        file: u32,
        module: u32,
        alias: &str,
        name: &str,
    ) -> Option<(Ids, super::Confidence)> {
        if self.js_tables.default_objects.is_empty() {
            return None;
        }
        let path = self.modules.modules[module as usize]
            .key
            .strip_prefix("js:")?;
        let source = self.path_index.get(path)?;
        let properties = self.js_tables.default_objects.get(source)?;
        let import = self.facts(file)?.imports.iter().find(|import| {
            import.alias.as_deref() == Some(alias) && !import.type_only && !import.reexport
        })?;
        if import.names.as_slice() == ["*"] {
            let mut named = self.js_exported(module, name);
            named.retain(|id| self.symbols[*id as usize].exported);
            return Some((named, super::Confidence::Exact));
        }
        if import.names.as_slice() != ["default"] {
            return None;
        }
        let Some(local) = properties.get(name).filter(|local| !local.is_empty()) else {
            return Some((Ids::new(), super::Confidence::Inferred));
        };
        let confidence = if local.as_str() == name {
            super::Confidence::Exact
        } else {
            super::Confidence::Inferred
        };
        Some((self.module_symbol(module, local, None), confidence))
    }

    /// `function Store() {}` as the class of `new Store()` and of `Store.prototype.open`.
    pub(super) fn js_constructor(
        &self,
        file: u32,
        imported: Option<&Target>,
        name: &str,
    ) -> Option<u32> {
        let named: Ids = match imported {
            Some(Target::Symbols(symbols)) => symbols.clone(),
            Some(_) => return None,
            None => self
                .named_symbols(file, self.facts(file)?, name)
                .filter(|(_, symbol)| *symbol.name == *name && symbol.parent.is_none())
                .map(|(local, _)| self.base[file as usize] + local as u32)
                .collect(),
        };
        let &[function] = named.as_slice() else {
            return None;
        };
        let symbol = &self.symbols[function as usize];
        // A function that returns another object constructs that one.
        let own = self.returns.get(&function).is_none_or(|result| {
            *result == symbol.name.as_str()
                || result
                    .strip_prefix(super::facts::VALUE_PREFIX)
                    .is_some_and(|value| !value.starts_with('{') && !value.starts_with("new "))
        });
        (symbol.kind == SymKind::Fn
            && own
            && self.file_type(symbol.file) == Some(FileType::JavaScript))
        .then_some(function)
    }

    /// `Store.open = function () {}`, a member of the function itself and not of its instances.
    pub(super) fn js_assigned_static(&self, member: u32) -> bool {
        let symbol = &self.symbols[member as usize];
        self.file_type(symbol.file) == Some(FileType::JavaScript)
            && symbol
                .signature
                .split_once(symbol.name.as_str())
                .is_some_and(|(owner, _)| owner.ends_with('.') && !owner.ends_with(".prototype."))
    }

    /// Whether the receiver is an object that a function constructs: `this`, except in
    /// `Store.open = function () {}`.
    pub(super) fn js_instance(&self, file: u32, scope: Option<u32>, receiver: &str) -> bool {
        receiver == "this"
            && !scope.is_some_and(|local| self.js_assigned_static(self.base[file as usize] + local))
    }

    /// Members of a constructor function: of its instances or of the function itself.
    pub(super) fn js_function_members(&self, function: u32, name: &str, instance: bool) -> Ids {
        let mut members = self.members(function, name);
        if self.file_type(self.symbols[function as usize].file) != Some(FileType::JavaScript) {
            return members;
        }
        members.retain(|member| self.js_assigned_static(*member) != instance);
        members
    }

    /// A type named in a comment: as the file sees the name, else the only class of that name.
    pub(super) fn documented_type(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        name: &str,
    ) -> Option<(Ids, super::Confidence)> {
        if let Some((types, _)) = self.resolve_type(file, imports, scope, name) {
            return Some((types, super::Confidence::Inferred));
        }
        if imports.is_some_and(|imports| imports.names.contains_key(name)) {
            return None;
        }
        let mut classes = self.by_name.get(name)?.iter().copied().filter(|&id| {
            let symbol = &self.symbols[id as usize];
            symbol.kind == SymKind::Class
                && !self.is_test(id)
                && matches!(
                    self.file_type(symbol.file),
                    Some(FileType::JavaScript | FileType::TypeScript)
                )
        });
        let class = classes.next()?;
        classes
            .next()
            .is_none()
            .then(|| (smallvec::smallvec![class], super::Confidence::Inferred))
    }

    /// `exports.name` of a required module whose exported value is `alias`.
    pub(super) fn commonjs_member(&self, file: u32, alias: &str, name: &str) -> Ids {
        let Some(module) = self
            .surface(file)
            .filter(|_| self.commonjs_context(file))
            .and_then(|surface| {
                surface.imports.iter().find(|import| {
                    import.names.is_empty() && import.alias.as_deref() == Some(alias)
                })
            })
            .and_then(|import| self.required_module(file, &import.spec))
        else {
            return Ids::new();
        };
        let mut found = self.js_exported(module, name);
        found.retain(|id| {
            let symbol = &self.symbols[*id as usize];
            symbol.exported
                || self.surface(symbol.file).is_some_and(|surface| {
                    surface.imports.iter().any(|import| {
                        import.reexport
                            && import
                                .names
                                .iter()
                                .any(|own| import.alias.as_deref().unwrap_or(own) == name)
                    })
                })
        });
        if found.is_empty() {
            found = self.commonjs_assigned(module, name, 0);
        }
        found
    }

    /// `Socket.Server = SocketServer` next to `module.exports = Socket`.
    fn commonjs_assigned(&self, module: u32, name: &str, depth: usize) -> Ids {
        let export = self.modules.modules[module as usize]
            .key
            .strip_prefix("js:")
            .and_then(|path| self.path_index.get(path))
            .filter(|&&file| depth < 8 && self.commonjs_context(file))
            .and_then(|&file| {
                let surface = self.surface(file)?;
                let export = surface.source_identity(SourceIdentityKind::CommonJsExport, 0)?;
                Some((file, export))
            });
        let Some((file, export)) = export else {
            return Ids::new();
        };
        if let Some(value) = export.strip_prefix("local:") {
            return self.assigned_member(file, value, name);
        }
        export
            .strip_prefix("module:")
            .and_then(|spec| self.required_module(file, spec))
            .map_or_else(Ids::new, |target| {
                self.commonjs_assigned(target, name, depth + 1)
            })
    }

    /// The declaration behind `module.exports = value`.
    pub(super) fn commonjs_value(&self, module: u32, depth: usize) -> Ids {
        if depth >= 8 {
            return Ids::new();
        }
        let Some(&file) = self.modules.modules[module as usize]
            .key
            .strip_prefix("js:")
            .and_then(|path| self.path_index.get(path))
        else {
            return Ids::new();
        };
        if !self.commonjs_context(file) {
            return Ids::new();
        }
        let Some(identity) = self
            .surface(file)
            .and_then(|surface| surface.source_identity(SourceIdentityKind::CommonJsExport, 0))
        else {
            return self.exported_at(module, MODULE_VALUE, depth + 1, false);
        };
        if let Some(index) = identity.strip_prefix("expression:") {
            return index.parse::<u32>().map_or_else(
                |_| Ids::new(),
                |index| smallvec::smallvec![self.base[file as usize] + index],
            );
        }
        if let Some(name) = identity.strip_prefix("local:") {
            let own = self.module_symbol(module, name, None);
            return match own.len() {
                0 => self.imported_as(file, name, depth + 1, false),
                1 => own,
                _ => Ids::new(),
            };
        }
        identity
            .strip_prefix("module:")
            .and_then(|spec| self.required_module(file, spec))
            .map_or_else(Ids::new, |target| self.commonjs_value(target, depth + 1))
    }

    fn required_module(&self, file: u32, spec: &str) -> Option<u32> {
        self.js_import_target(file, spec, true)
            .map(|target| self.module_of(target.value_file))
    }

    /// Whether the file loads modules by `const store = require("./store")`.
    fn requires_modules(&self, file: u32) -> bool {
        self.surface(file).is_some_and(|surface| {
            surface.imports.iter().enumerate().any(|(index, _)| {
                u32::try_from(index).ok().is_some_and(|index| {
                    surface
                        .source_identity(SourceIdentityKind::CommonJsRequire, index)
                        .is_some()
                })
            })
        })
    }

    pub(super) fn commonjs_context(&self, file: u32) -> bool {
        let path = self.input.files[file as usize].path.as_str();
        if path
            .rsplit('.')
            .next()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("cjs"))
        {
            return true;
        }
        if path
            .rsplit('.')
            .next()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mjs"))
        {
            return false;
        }
        let mut directory = parent_dir(path);
        loop {
            if let Some(&package) = self
                .path_index
                .get(join(directory, "package.json").as_str())
            {
                return self.facts(package).is_some_and(|facts| {
                    facts
                        .source_identity(SourceIdentityKind::TypeScriptPackageType, 0)
                        .is_some_and(|identity| {
                            !matches!(identity, "unproven" | "typescript_package:v1:module")
                        })
                });
            }
            if directory.is_empty() {
                return true;
            }
            directory = parent_dir(directory);
        }
    }

    pub(super) fn js_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        let typed_source = self.file_type(file) != Some(FileType::JavaScript);
        let only_types = |symbols: &[u32]| {
            typed_source
                && !symbols.is_empty()
                && symbols.iter().all(|&symbol| {
                    matches!(
                        self.symbols[symbol as usize].kind,
                        SymKind::Iface | SymKind::Alias
                    )
                })
        };
        // An empty spec is a local `export { a as b }`, which binds nothing in this file.
        for (position, import) in facts
            .imports
            .iter()
            .enumerate()
            .filter(|(_, import)| !import.spec.is_empty())
        {
            imports.line = import.line;
            let require = u32::try_from(position).ok().is_some_and(|index| {
                facts.source_identity(SourceIdentityKind::CommonJsRequire, index)
                    == Some("unshadowed")
            });
            let selected = self
                .js_import_target(file, &import.spec, require)
                .or_else(|| {
                    self.component_module(file, &import.spec)
                        .map(|found| JsImportTarget {
                            value_file: found,
                            type_file: found,
                        })
                });
            let Some(selected) = selected else {
                if import.spec.starts_with("@salesforce/") {
                    if let Some(described) = self.component_schema(&import.spec) {
                        imports.file(described);
                    }
                    let method = self.component_import(file, &import.spec);
                    if let (Some(method), Some(name)) = (method, import.names.first()) {
                        let local = import.alias.unwrap_or(*name);
                        imports.names.insert(local.to_string(), method);
                        continue;
                    }
                }
                if self
                    .js_tables
                    .deno_may_remap(&self.input.files[file as usize].path, &import.spec)
                    && let Some(target) = self.workspace_import_candidate(file, &import.spec)
                    && target != file
                {
                    imports
                        .inferred_files
                        .get_or_insert_with(|| Box::new(Ids::new()))
                        .push(target);
                    let module = self.module_of(target);
                    for name in &import.names {
                        if name.is_empty() || matches!(name.as_str(), "*" | "default") {
                            continue;
                        }
                        let local = import.alias.unwrap_or(*name);
                        let found: Ids = self
                            .exported(module, name)
                            .into_iter()
                            .filter(|&symbol| self.symbols[symbol as usize].exported)
                            .collect();
                        if found.is_empty() {
                            continue;
                        }
                        imports
                            .inferred_names
                            .get_or_insert_with(|| Box::new(HashMap::default()))
                            .entry(local.to_string())
                            .and_modify(|entry| entry.0.clear())
                            .or_insert((found, import.type_only));
                    }
                }
                if require && let Some(alias) = import.alias {
                    imports
                        .names
                        .insert(alias.to_string(), Target::External(import.spec.to_string()));
                }
                let package = package_name(&import.spec);
                if !package.is_empty() {
                    imports.externals.push(package.clone());
                    for name in &import.names {
                        let local = import.alias.unwrap_or(*name);
                        if !local.is_empty() && local != "*" {
                            imports
                                .names
                                .insert(local.to_string(), Target::External(package.clone()));
                        }
                    }
                }
                continue;
            };
            let target = self.module_of(selected.type_file);
            imports.modules.push(target);
            let mut type_dependency = import.type_only;
            let mut value_dependency = !import.type_only && import.names.is_empty();
            // `const util = require("./util")`: the alias names the exported value or, where the
            // source shows none, the whole module.
            if import.names.is_empty()
                && let Some(alias) = &import.alias
            {
                let value = if require {
                    self.commonjs_value(self.module_of(selected.value_file), 0)
                } else {
                    Ids::new()
                };
                let bound = if value.is_empty() {
                    Target::Module(target)
                } else {
                    Target::Symbols(value)
                };
                imports.names.insert(alias.to_string(), bound);
            }
            for name in &import.names {
                let local = import.alias.unwrap_or(*name);
                let mut imported_type_only = false;
                match name.as_str() {
                    "" => {}
                    "*" if import.alias.is_none() => imports.globs.push(target),
                    "*" => {
                        imports
                            .names
                            .insert(local.to_string(), Target::Module(target));
                    }
                    "default"
                        if !import.type_only
                            && selected.type_file == selected.value_file
                            && self
                                .js_tables
                                .default_objects
                                .contains_key(&selected.value_file) =>
                    {
                        imports.names.insert(
                            local.to_string(),
                            Target::Module(self.module_of(selected.value_file)),
                        );
                    }
                    "default" => {
                        let found = self.default_export(target, &local, 0);
                        imported_type_only =
                            found.as_ref().is_some_and(|symbols| only_types(symbols));
                        let bound = found.map_or(Target::Module(target), Target::Symbols);
                        imports.names.insert(local.to_string(), bound);
                    }
                    name => {
                        let found = self.exported(target, name);
                        imported_type_only = only_types(&found);
                        if imported_type_only
                            && let Some(&symbol) = found.first()
                            && let home = self.module_of(self.symbols[symbol as usize].file)
                            && let Some(space) = self.exported_namespace(home, name, DEEPEST - 1)
                        {
                            imports
                                .js_namespaces
                                .get_or_insert_with(|| Box::new(HashMap::default()))
                                .insert(local.to_string(), space);
                        }
                        if !found.is_empty() {
                            imports
                                .names
                                .insert(local.to_string(), Target::Symbols(found));
                        } else if let Some(space) = self.exported_namespace(target, name, 0) {
                            imports
                                .names
                                .insert(local.to_string(), Target::Module(space));
                        }
                    }
                }
                if !import.type_only {
                    type_dependency |= imported_type_only;
                    value_dependency |= !imported_type_only;
                }
            }
            // TS value imports use the selected declaration for typing as well as
            // the emitted value file. A plain require call has no ES import binding.
            let require_binding = import.names.is_empty() && import.alias.is_some();
            type_dependency |= typed_source
                && value_dependency
                && !require_binding
                && selected.type_file != selected.value_file;
            if type_dependency {
                imports.file(selected.type_file);
            }
            if value_dependency && (!type_dependency || selected.value_file != selected.type_file) {
                imports.file(selected.value_file);
            }
        }
    }

    pub(super) fn js_module(&self, file: u32, spec: &str) -> Option<u32> {
        self.js_import_target(file, spec, false)
            .map(|target| self.module_of(target.type_file))
    }

    fn js_import_target(&self, file: u32, spec: &str, require: bool) -> Option<JsImportTarget> {
        let path = self.input.files[file as usize].path.as_str();
        if self.js_tables.deno_may_remap(path, spec) {
            return None;
        }
        self.js_import_target_unmapped(file, spec, require)
    }

    /// A unique in-root package explicitly named as a workspace dependency is a possible Node
    /// target even when a Deno map can choose another one. It proves no imported symbol.
    fn workspace_import_candidate(&self, file: u32, spec: &str) -> Option<u32> {
        if spec.contains(':') {
            return None;
        }
        let package = package_name(spec);
        let mut packages = self
            .js_tables
            .packages
            .iter()
            .filter(|(name, _, _)| name == &package);
        let (_, _, package_dir) = packages.next()?;
        if package.is_empty() || packages.next().is_some() {
            return None;
        }
        let package_manifest = self
            .path_index
            .get(join(package_dir, "package.json").as_str())
            .and_then(|&file| self.facts(file))?
            .manifest
            .as_ref()?;
        if package_manifest
            .source_roots
            .first()
            .is_some_and(|entry| normalize_in_root(package_dir, entry).is_none())
        {
            return None;
        }
        let path = &self.input.files[file as usize].path;
        let mut aliases = Vec::new();
        if self.js_tables.alias_bases(path, spec, &mut aliases) || !aliases.is_empty() {
            return None;
        }
        let mut dir = parent_dir(path);
        loop {
            let manifest_path = join(dir, "package.json");
            if let Some(&manifest_file) = self.path_index.get(manifest_path.as_str()) {
                let manifest = self.facts(manifest_file)?.manifest.as_ref()?;
                if !manifest
                    .deps
                    .iter()
                    .any(|(name, version)| name == &package && version.starts_with("workspace:"))
                {
                    return None;
                }
                return self
                    .js_import_target_unmapped(file, spec, false)
                    .map(|target| target.type_file);
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent_dir(dir);
        }
    }

    /// `lib/index.js` of `"main": "lib/index.js"` in the package of a folder.
    fn package_main(&self, folder: &str) -> Option<String> {
        let &package = self.path_index.get(join(folder, "package.json").as_str())?;
        let entry = self
            .facts(package)?
            .manifest
            .as_ref()?
            .source_roots
            .first()?;
        normalize_in_root(folder, entry)
    }

    fn js_import_target_unmapped(
        &self,
        file: u32,
        spec: &str,
        require: bool,
    ) -> Option<JsImportTarget> {
        let path = &self.input.files[file as usize].path;
        let dir = parent_dir(path);
        let typescript = self.file_type(file) != Some(FileType::JavaScript);
        let tables = &self.js_tables;
        let mut bases: Vec<String> = Vec::new();
        if spec.starts_with('.') {
            if require && !typescript && self.commonjs_context(file) {
                let base = normalize_in_root(dir, spec)?;
                // Explicit directories cannot select a sibling file.
                if matches!(spec.rsplit('/').next(), Some("" | "." | "..")) {
                    let main = self.package_main(&base);
                    bases.push(main.unwrap_or_else(|| join(&base, "index.js")));
                } else {
                    bases.push(base);
                }
            } else {
                let base = normalize(&join(dir, spec));
                // `.`, `..` and `./dir/` name a directory, never the file beside it: what its
                // package calls its main file, else the index.
                let folder = matches!(spec.rsplit('/').next(), Some("" | "." | ".."));
                let main = folder.then(|| self.package_main(&base)).flatten();
                bases.extend(main);
                bases.push(match folder {
                    true => join(&base, "index"),
                    false => base,
                });
            }
        } else {
            let unproven =
                tables.alias_bases(&self.input.files[file as usize].path, spec, &mut bases);
            if !unproven && !tables.exports.is_empty() {
                let require = require || path.ends_with(".cjs") || self.requires_modules(file);
                tables.export_bases(path, spec, require, &mut bases);
            }
            for (name, entry, package_root) in tables.packages.iter().filter(|_| !unproven) {
                if spec == name {
                    bases.push(entry.clone());
                    bases.push(normalize(&join(package_root, "src/index")));
                } else if let Some(rest) = spec.strip_prefix(&format!("{name}/")) {
                    let package_dir = parent_dir(entry);
                    let package_dir = package_dir.strip_suffix("/src").unwrap_or(package_dir);
                    bases.push(normalize(&join(package_dir, rest)));
                    // Subpath exports point at build output (`dist/utils/*.js`) that the tree
                    // does not hold; the sources live under the package's `src/`.
                    bases.push(normalize(&join(package_root, &format!("src/{rest}"))));
                    bases.push(normalize(&join(package_root, rest)));
                }
            }
        }
        let module_at = |path: &str| {
            let &target = self.path_index.get(path)?;
            let record = &self.input.files[target as usize];
            (record.role.is_extracted()
                && matches!(
                    record.file_type,
                    Some(
                        FileType::JavaScript
                            | FileType::TypeScript
                            | FileType::Vue
                            | FileType::Svelte
                            | FileType::Astro
                            | FileType::Css
                    )
                ))
            .then_some(JsImportTarget {
                value_file: target,
                type_file: target,
            })
        };
        let probe = |stem: &str, extensions: &[&str]| {
            let mut path = String::with_capacity(stem.len() + 12);
            path.push_str(stem);
            extensions.iter().find_map(|extension| {
                path.truncate(stem.len());
                path.push_str(extension);
                let mut selected = module_at(&path)?;
                // A declaration selected by extension substitution supplies types;
                // an existing runtime sibling supplies the value dependency. Explicit
                // declaration paths reach module_at directly and retain their identity.
                let runtime = match *extension {
                    ".d.ts" => &[".js", ".jsx"][..],
                    ".d.mts" => &[".mjs"][..],
                    ".d.cts" => &[".cjs"][..],
                    _ => &[],
                };
                for extension in runtime {
                    path.truncate(stem.len());
                    path.push_str(extension);
                    if let Some(found) = module_at(&path) {
                        selected.value_file = found.value_file;
                        break;
                    }
                }
                Some(selected)
            })
        };
        bases.iter().find_map(|base| {
            // Probe concrete files while retaining TypeScript's source/declaration substitution.
            // Module-system extensions are never guessed by the extensionless route below.
            for (extension, typed) in [
                (".js", &[".ts", ".tsx", ".d.ts"][..]),
                (".mjs", &[".mts", ".d.mts"][..]),
                (".cjs", &[".cts", ".d.cts"][..]),
            ] {
                if let Some(stem) = base.strip_suffix(extension) {
                    return if typescript {
                        probe(stem, typed).or_else(|| module_at(base))
                    } else {
                        module_at(base).or_else(|| {
                            // Source trees may hold the implementation before compilation.
                            probe(stem, &typed[..typed.len() - 1])
                        })
                    };
                }
            }
            if strip_extension(base) != base {
                return module_at(base);
            }
            let extensions = if typescript {
                &[
                    ".ts", ".tsx", ".d.ts", ".js", ".jsx", ".vue", ".svelte", ".astro",
                ][..]
            } else {
                &[".js", ".jsx", ".ts", ".tsx", ".vue", ".svelte", ".astro"][..]
            };
            module_at(base)
                .or_else(|| probe(base, extensions))
                .or_else(|| probe(&format!("{base}/index"), extensions))
        })
    }

    /// Exported symbols `name` of a module, following `export { name } from` and
    /// `export * from` re-exports (depth max 8).
    fn exported(&self, module: u32, name: &str) -> Ids {
        self.exported_at(module, name, 0, true)
    }

    /// The module that `name` of a module stands for: `export * as name from "./kinds"` and
    /// `import * as name from "./kinds"; export { name }`, also passed on by further modules.
    fn exported_namespace(&self, module: u32, name: &str, depth: usize) -> Option<u32> {
        if depth >= DEEPEST {
            return None;
        }
        self.modules.files_of(module).iter().find_map(|&file| {
            let surface = self.input.surfaces[file as usize].as_ref()?;
            let written = |reexport: bool, wanted: &str| {
                surface
                    .imports
                    .iter()
                    .filter(|import| import.reexport == reexport)
                    .find_map(|import| {
                        let local = |name: &Name| import.alias.unwrap_or(*name);
                        let found = import
                            .names
                            .iter()
                            .find(|name| local(name).as_str() == wanted)?;
                        Some((import, found.as_str()))
                    })
            };
            let follow = |spec: &str, original: &str| {
                let target = self.js_module(file, spec)?;
                match original {
                    "*" => Some(target),
                    original => self.exported_namespace(target, original, depth + 1),
                }
            };
            if let Some((import, original)) = written(true, name) {
                if !import.spec.is_empty() {
                    return follow(&import.spec, original);
                }
                let (import, original) = written(false, original)?;
                return follow(&import.spec, original);
            }
            surface
                .imports
                .iter()
                .filter(|import| {
                    import.reexport
                        && import.alias.is_none()
                        && import.names.iter().any(|name| name == "*")
                })
                .find_map(|import| {
                    let target = self.js_module(file, &import.spec)?;
                    self.exported_namespace(target, name, depth + 1)
                })
        })
    }

    /// Whether a file has a scope of its own: it imports or exports. A plain script shares the
    /// names of every other one of its page.
    pub(super) fn is_js_module(&self, file: u32) -> bool {
        self.surface(file)
            .is_some_and(|surface| !surface.imports.is_empty())
    }

    /// The module that `api.kinds` means where `api` is an imported one: `export * as kinds`.
    pub(super) fn js_module_path(&self, imports: &Imports, path: &str) -> Option<u32> {
        let mut names = path.split('.');
        let head = names.next()?;
        let module = match imports.names.get(head)? {
            Target::Module(module) => *module,
            _ => *imports.js_namespaces.as_ref()?.get(head)?,
        };
        names.try_fold(module, |module, name| {
            self.modules.modules[module as usize]
                .key
                .starts_with("js:")
                .then(|| self.exported_namespace(module, name, 0))?
        })
    }

    pub(super) fn js_exported(&self, module: u32, name: &str) -> Ids {
        self.exported_at(module, name, 0, true)
    }

    fn exported_at(&self, module: u32, name: &str, depth: usize, declarations: bool) -> Ids {
        // TypeScript namespaces are module symbols that importers name.
        let own: Ids = self.module_symbol(module, name, None);
        if !own.is_empty() {
            return own;
        }
        if depth >= DEEPEST {
            return if declarations {
                self.js_declaration_module(module)
                    .map_or_else(Ids::new, |declaration| {
                        self.module_symbol(declaration, name, None)
                    })
            } else {
                own
            };
        }
        for &file in self.modules.files_of(module) {
            let file = file as usize;
            let Some(surface) = self.input.surfaces[file].as_ref() else {
                continue;
            };
            for import in surface.imports.iter().filter(|import| import.reexport) {
                let forwards = import.names.iter().any(|imported| {
                    let exposed = import.alias.as_deref().unwrap_or(imported);
                    exposed == name
                        || (imported == "*" && import.alias.is_none() && name != "default")
                });
                if !forwards {
                    continue;
                }
                let original = import
                    .names
                    .iter()
                    .find(|imported| import.alias.as_deref().unwrap_or(imported) == name)
                    .map_or(name, |imported| imported.as_str());
                let found = if import.spec.is_empty() {
                    // `export { a as b }`: a declaration of this file or a name it imports.
                    let own = self.module_symbol(module, original, None);
                    if own.is_empty() {
                        self.imported_as(file as u32, original, depth, declarations)
                    } else {
                        own
                    }
                } else if original == MODULE_VALUE {
                    self.required_module(file as u32, &import.spec)
                        .map_or_else(Ids::new, |target| self.commonjs_value(target, depth + 1))
                } else if let Some(target) = self.js_module(file as u32, &import.spec) {
                    if original == "default" {
                        self.default_export(target, name, depth + 1)
                            .unwrap_or_default()
                    } else {
                        self.exported_at(target, original, depth + 1, declarations)
                    }
                } else {
                    continue;
                };
                if !found.is_empty() {
                    return found;
                }
            }
        }
        declarations
            .then(|| self.js_declaration_module(module))
            .flatten()
            .map_or_else(Ids::new, |declaration| {
                // Declaration context is not another re-export hop.
                self.exported_at(declaration, name, depth, false)
            })
    }

    /// `open` of `const store = { open() {} }` and of `store.open = open` in its file.
    pub(super) fn js_object_members(&self, objects: &[u32], name: &str) -> Ids {
        let mut found = Ids::new();
        for &object in objects {
            if matches!(
                self.symbols[object as usize].kind,
                SymKind::Const | SymKind::Var
            ) {
                let members = self.by_name.get(name).into_iter().flatten().copied();
                found.extend(members.filter(|&member| {
                    let member = &self.symbols[member as usize];
                    member.parent == object && member.kind.is_callable()
                }));
            }
            found.extend(self.js_member_value(object, name));
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// `isCancel` of the value `axios` after `axios.isCancel = isCancel` in its file.
    pub(super) fn js_member_value(&self, owner: u32, name: &str) -> Ids {
        let owner = &self.symbols[owner as usize];
        if owner.parent != u32::MAX {
            return Ids::new();
        }
        self.assigned_member(owner.file, &owner.name, name)
    }

    /// The value of `owner.name = value` in the file.
    fn assigned_member(&self, file: u32, owner: &str, name: &str) -> Ids {
        let Some(value) = self
            .js_tables
            .member_values
            .get(&file)
            .and_then(|values| values.get(&format!("{owner}.{name}")))
            .filter(|value| !value.is_empty())
        else {
            return Ids::new();
        };
        let own = self.module_symbol(self.module_of(file), value, None);
        if own.is_empty() {
            self.imported_as(file, value, 0, false)
        } else {
            own
        }
    }

    /// What the import lines of a file bind to the local name.
    fn imported_as(&self, file: u32, local: &str, depth: usize, declarations: bool) -> Ids {
        let imports = self
            .surface(file)
            .map_or(&[][..], |surface| surface.imports);
        imports
            .iter()
            .filter(|import| !import.reexport && !import.spec.is_empty())
            .find_map(|import| {
                // `const run = require("./run")`.
                if import.names.is_empty() && import.alias.as_deref() == Some(local) {
                    let target = self.required_module(file, &import.spec)?;
                    return Some(self.commonjs_value(target, depth + 1));
                }
                let name = import.names.iter().find(|name| {
                    **name != "*" && import.alias.as_deref().unwrap_or(name) == local
                })?;
                let target = self.js_module(file, &import.spec)?;
                if *name == "default" {
                    self.default_export(target, local, depth + 1)
                } else {
                    Some(self.exported_at(target, name, depth + 1, declarations))
                }
            })
            .unwrap_or_default()
    }

    /// Declaration context for a concrete runtime file, never another runtime sibling.
    pub(super) fn js_declaration_module(&self, module: u32) -> Option<u32> {
        // Asked for every candidate of a name, while the answer depends on the paths alone. Filled
        // by one thread: a worker that waits for others here could take up a file that waits for
        // this table.
        let declarations = self.js_declarations.get_or_init(|| {
            (0..self.modules.modules.len() as u32)
                .map(|module| self.find_js_declaration_module(module).unwrap_or(NONE))
                .collect()
        });
        declarations
            .get(module as usize)
            .copied()
            .filter(|&found| found != NONE)
    }

    fn find_js_declaration_module(&self, module: u32) -> Option<u32> {
        let key = self.modules.modules[module as usize].key.as_str();
        let path = key.strip_prefix("js:")?;
        let (stem, declaration) = if let Some(stem) = path.strip_suffix(".js") {
            self.modules.get(key.strip_suffix(".js")?)?;
            (stem, ".d.ts")
        } else if let Some(stem) = path.strip_suffix(".jsx") {
            self.modules.get(key.strip_suffix(".jsx")?)?;
            (stem, ".d.ts")
        } else if let Some(stem) = path.strip_suffix(".mjs") {
            (stem, ".d.mts")
        } else {
            (path.strip_suffix(".cjs")?, ".d.cts")
        };
        let mut path = String::with_capacity(stem.len() + declaration.len());
        path.push_str(stem);
        path.push_str(declaration);
        let &file = self.path_index.get(path.as_str())?;
        let record = &self.input.files[file as usize];
        (record.role.is_extracted() && record.file_type == Some(FileType::TypeScript))
            .then(|| self.module_of(file))
    }

    /// `Deno.open` without an import: the member of a namespace every file sees. Packages of one
    /// repository can each declare it: the closest one is meant.
    pub(super) fn typescript_global_member(
        &self,
        file: u32,
        imports: Option<&Imports>,
        namespace: &str,
        name: &str,
    ) -> Option<Ids> {
        if !matches!(
            self.file_type(file),
            Some(FileType::TypeScript | FileType::JavaScript)
        ) {
            return None;
        }
        let declared = self.js_tables.global_namespaces.get(namespace)?;
        if imports.is_some_and(|imports| imports.names.contains_key(namespace)) {
            return None;
        }
        let path = |file: u32| self.input.files[file as usize].path.split('/');
        let shared = |declaring: u32| {
            let segments = path(declaring).zip(path(file));
            segments.take_while(|(a, b)| a == b).count()
        };
        let closest = declared.iter().map(|&(file, _)| shared(file)).max()?;
        let found: Ids = declared
            .iter()
            .filter(|(file, _)| shared(*file) == closest)
            .flat_map(|&(file, local)| self.members_direct(self.base[file as usize] + local, name))
            .collect();
        (!found.is_empty()).then_some(found)
    }

    /// The declaration a module exports as default. Where the source names none, a declaration
    /// called like the import, then the only exported class or function, stands for it.
    fn default_export(&self, module: u32, local: &str, depth: usize) -> Option<Ids> {
        let value = self.commonjs_value(module, depth);
        if !value.is_empty() {
            return Some(value);
        }
        let files = self.modules.files_of(module);
        let exports = files.iter().filter_map(|&file| self.surface(file));
        let written = exports
            .flat_map(|surface| surface.imports)
            .filter(|import| import.reexport)
            .any(|import| {
                let mut names = import.names.iter();
                names.any(|name| import.alias.as_deref().unwrap_or(name) == "default")
            });
        if written {
            let found = self.exported_at(module, "default", depth + 1, false);
            return (!found.is_empty()).then_some(found);
        }
        let named = self.exported_at(module, local, depth + 1, false);
        if !named.is_empty() {
            return Some(named);
        }
        let candidates: Ids = files
            .iter()
            .flat_map(|&file| {
                let symbols = self
                    .surface(file)
                    .map_or(0, |surface| surface.symbols.len());
                let base = self.base[file as usize];
                base..base + symbols as u32
            })
            .filter(|&id| {
                let symbol = &self.symbols[id as usize];
                symbol.parent == u32::MAX
                    && symbol.exported
                    && matches!(symbol.kind, SymKind::Class | SymKind::Fn)
            })
            .collect();
        match candidates.len() {
            1 => Some(candidates),
            0 => self
                .js_declaration_module(module)
                .and_then(|declaration| self.default_export(declaration, local, depth)),
            _ => None,
        }
    }
}

/// External package of a bare specifier: `@scope/name` or the first segment.
pub(super) fn package_name(spec: &str) -> String {
    if spec.starts_with('.') || spec.starts_with('/') {
        return String::new();
    }
    let mut parts = spec.split('/');
    match (parts.next(), parts.next()) {
        (Some(scope), Some(name)) if scope.starts_with('@') => format!("{scope}/{name}"),
        (Some(first), _) => first.trim_start_matches("node:").to_owned(),
        _ => String::new(),
    }
}

fn join(dir: &str, path: &str) -> String {
    if dir.is_empty() || path.starts_with('/') {
        path.trim_start_matches('/').to_owned()
    } else {
        format!("{dir}/{path}")
    }
}

/// A path relative to the indexed root, rejecting paths whose meaning depends on outside files.
pub(super) fn normalize_in_root(dir: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains(['\\', '\0']) {
        return None;
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Resolves `.` and `..` segments; never climbs above the root.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specifiers_normalize_and_packages_are_named() {
        assert_eq!(normalize("src/app/../lib/./x"), "src/lib/x");
        assert_eq!(strip_extension("src/a.d.ts"), "src/a");
        assert_eq!(strip_extension("src/a.service.ts"), "src/a.service");
        assert_eq!(package_name("@scope/pkg/sub"), "@scope/pkg");
        assert_eq!(package_name("react-dom/client"), "react-dom");
        assert_eq!(package_name("node:fs"), "fs");
        assert_eq!(package_name("./x"), "");
    }

    #[test]
    fn module_keys_drop_extensions() {
        assert_eq!(module_key("web/src/index.tsx"), "js:web/src/index");
    }

    #[test]
    #[cfg(feature = "lang-typescript")]
    fn runtime_symbols_do_not_merge_with_siblings_but_keep_api_context() -> std::io::Result<()> {
        use crate::domain::graph::EdgeKind;
        use crate::infra::testdir::TestDir;

        let root = TestDir::new("javascript-runtime-symbols")?;
        root.write(
            "api.js",
            "export function execute() {}\nfunction factory() { return { contract() {} }; }\nvar { contract } = factory();\nexport { contract };\n",
        )?;
        root.write("api.jsx", "export function execute() {}\n")?;
        root.write(
            "api.d.ts",
            "export declare function execute(): void;\nexport declare function contract(): void;\n",
        )?;
        root.write("api.mjs", "export function execute() {}\n")?;
        root.write("api.cjs", "exports.execute = function execute() {};\n")?;
        root.write("default.js", "export default class Runtime {}\n")?;
        root.write("default.d.ts", "export default class Declared {}\n")?;
        root.write("view.js", "export class Failure { serialize() {} }\n")?;
        root.write(
            "view.d.ts",
            "export declare class Failure { serialize(): string; }\nexport declare class Headers { serialize(): string; }\n",
        )?;
        root.write(
            "barrel.js",
            "export { execute as forwarded } from './api.js';\n",
        )?;
        for depth in 0..=8 {
            let target = if depth == 0 {
                "api.js".to_owned()
            } else {
                format!("deep-{}.js", depth - 1)
            };
            root.write(
                &format!("deep-{depth}.js"),
                &format!("export * from './{target}';\n"),
            )?;
        }
        for (name, source) in [
            (
                "client-direct.js",
                "import { execute } from './api.js';\nexecute();\n",
            ),
            (
                "client-namespace.js",
                "import * as api from './api.js';\napi.execute();\n",
            ),
            (
                "client-forwarded.js",
                "import { forwarded } from './barrel.js';\nforwarded();\n",
            ),
            (
                "client-contract.js",
                "import * as api from './api.js';\napi.contract();\n",
            ),
            (
                "client-default.js",
                "import Declared from './default.js';\nnew Declared();\n",
            ),
            (
                "client-jsx.js",
                "import { execute } from './api.jsx';\nexecute();\n",
            ),
            (
                "client-unknown.js",
                "import { Failure } from './view.js';\nresponse.serialize();\n",
            ),
            (
                "client-deep.js",
                "import { contract } from './deep-7.js';\ncontract();\n",
            ),
            (
                "client-too-deep.js",
                "import { contract } from './deep-8.js';\ncontract();\n",
            ),
        ] {
            root.write(name, source)?;
        }
        let graph = super::super::tests::graph_of(root.path())?;
        let mut calls: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .filter(|edge| {
                edge.source as usize >= graph.symbols.len()
                    && graph.files[edge.source as usize - graph.symbols.len()]
                        .path
                        .starts_with("client-")
            })
            .map(|edge| {
                let target = &graph.symbols[edge.target as usize];
                (
                    graph.files[target.file as usize].path.as_str(),
                    target.name.as_str(),
                )
            })
            .collect();
        calls.sort_unstable();
        assert_eq!(
            calls,
            [
                ("api.d.ts", "contract"),
                ("api.d.ts", "contract"),
                ("api.js", "execute"),
                ("api.js", "execute"),
                ("api.js", "execute"),
                ("api.jsx", "execute"),
                ("default.js", "Runtime"),
            ]
        );
        let clients: Vec<_> = graph
            .files
            .iter()
            .filter(|file| file.path.starts_with("client-"))
            .map(|file| file.module)
            .collect();
        let declarations: Vec<_> = graph
            .files
            .iter()
            .filter(|file| file.path.ends_with(".d.ts"))
            .map(|file| file.module)
            .collect();
        assert!(
            !graph
                .module_edges
                .iter()
                .any(|edge| clients.contains(&edge.source) && declarations.contains(&edge.target))
        );
        Ok(())
    }

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn typescript_value_import_can_be_named_type() -> std::io::Result<()> {
        use crate::domain::graph::EdgeKind;
        use crate::infra::testdir::TestDir;

        let root = TestDir::new("typescript-import-named-type")?;
        root.write("api.ts", "export function type(): void {}\n")?;
        root.write(
            "entry.ts",
            "import { type as named } from './api.js';\nnamed();\n",
        )?;
        root.write(
            "barrel.ts",
            "export { type /* alias */ as named } from './api.js';\n",
        )?;
        root.write(
            "consumer.ts",
            "import { named as forwarded } from './barrel.js';\nforwarded();\n",
        )?;
        let graph = super::super::tests::graph_of(root.path())?;
        let targets: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .filter_map(|edge| graph.symbols.get(edge.target as usize))
            .map(|symbol| {
                (
                    graph.files[symbol.file as usize].path.as_str(),
                    symbol.name.as_str(),
                )
            })
            .collect();
        assert_eq!(targets, [("api.ts", "type"), ("api.ts", "type")]);
        Ok(())
    }

    #[test]
    #[cfg(feature = "lang-typescript")]
    fn imports_link_runtime_and_type_files_by_their_declared_role() -> std::io::Result<()> {
        use crate::domain::graph::EdgeKind;
        use crate::infra::testdir::TestDir;

        let root = TestDir::new("javascript-import-roles")?;
        root.write(
            "api.js",
            "export function execute() {}\nexport function type() {}\n",
        )?;
        root.write(
            "api.d.ts",
            "export declare function execute(): void;\nexport declare function type(): void;\nexport interface Api {}\nexport type ApiAlias = Api;\n",
        )?;
        root.write(
            "runtime.js",
            "import { execute } from './api.js';\nexecute();\n",
        )?;
        root.write(
            "value.ts",
            "import { execute } from './api.js';\nexecute();\n",
        )?;
        root.write(
            "types.ts",
            "import type { Api } from './api.js';\nlet value: Api;\n",
        )?;
        root.write(
            "mixed.ts",
            "import { execute, type Api } from './api.js';\nlet value: Api;\nexecute();\n",
        )?;
        root.write(
            "barrel.ts",
            "export type { Api } from './api.js';\nexport { execute } from './api.js';\n",
        )?;
        for (name, source) in [
            (
                "named-type.ts",
                "import { type as named } from './api.js';\nnamed();\n",
            ),
            (
                "namespace-types.ts",
                "import type * as api from './api.js';\nlet value: api.Api;\n",
            ),
            (
                "namespace-values.ts",
                "import * as api from './api.js';\napi.execute();\n",
            ),
            (
                "empty.ts",
                "import type {} from './api.js'; import {} from './api.js';\n",
            ),
            (
                "decl-path.ts",
                "import type { Api } from './api.d.ts';\nlet value: Api;\n",
            ),
            (
                "only.ts",
                "import { Only } from './only-api';\nlet value: Only;\n",
            ),
            (
                "implicit-types.ts",
                "import { Api } from './api.js';\nlet value: Api;\n",
            ),
            (
                "implicit-alias.ts",
                "import { ApiAlias } from './api.js';\nlet value: ApiAlias;\n",
            ),
            (
                "implicit-mixed.ts",
                "import { execute, Api } from './api.js';\nlet value: Api;\nexecute();\n",
            ),
        ] {
            root.write(name, source)?;
        }
        root.write("only-api.d.ts", "export interface Only {}\n")?;
        let graph = super::super::tests::graph_of(root.path())?;
        let mut imports: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Imports)
            .map(|edge| {
                (
                    graph.files[edge.source as usize - graph.symbols.len()]
                        .path
                        .as_str(),
                    graph.files[edge.target as usize - graph.symbols.len()]
                        .path
                        .as_str(),
                )
            })
            .collect();
        imports.sort_unstable();
        assert_eq!(
            imports,
            [
                ("barrel.ts", "api.d.ts"),
                ("barrel.ts", "api.js"),
                ("decl-path.ts", "api.d.ts"),
                ("empty.ts", "api.d.ts"),
                ("empty.ts", "api.js"),
                ("implicit-alias.ts", "api.d.ts"),
                ("implicit-mixed.ts", "api.d.ts"),
                ("implicit-mixed.ts", "api.js"),
                ("implicit-types.ts", "api.d.ts"),
                ("mixed.ts", "api.d.ts"),
                ("mixed.ts", "api.js"),
                ("named-type.ts", "api.d.ts"),
                ("named-type.ts", "api.js"),
                ("namespace-types.ts", "api.d.ts"),
                ("namespace-values.ts", "api.d.ts"),
                ("namespace-values.ts", "api.js"),
                ("only.ts", "only-api.d.ts"),
                ("runtime.js", "api.js"),
                ("types.ts", "api.d.ts"),
                ("value.ts", "api.d.ts"),
                ("value.ts", "api.js"),
            ]
        );
        Ok(())
    }

    #[test]
    fn javascript_commonjs_extensions_must_be_named() -> std::io::Result<()> {
        use crate::domain::graph::EdgeKind;
        use crate::infra::testdir::TestDir;

        let root = TestDir::new("javascript-commonjs-extensions")?;
        root.write("helper.cjs", "exports.work = function work() {};\n")?;
        root.write("helper.mjs", "export function work() {}\n")?;
        root.write("helper.d.cts", "export declare function work(): void;\n")?;
        root.write("helper.d.mts", "export declare function work(): void;\n")?;
        root.write(
            "omitted.cjs",
            "const helper = require('./helper');\nhelper.work();\n",
        )?;
        root.write(
            "explicit.cjs",
            "const helper = require('./helper.cjs');\nhelper.work();\n",
        )?;
        root.write("esm.mjs", "import { work } from './helper.mjs';\nwork();\n")?;
        let graph = super::super::tests::graph_of(root.path())?;
        let imports: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Imports)
            .map(|edge| {
                (
                    graph.files[edge.source as usize - graph.symbols.len()]
                        .path
                        .as_str(),
                    graph.files[edge.target as usize - graph.symbols.len()]
                        .path
                        .as_str(),
                )
            })
            .collect();
        assert_eq!(
            imports,
            [("esm.mjs", "helper.mjs"), ("explicit.cjs", "helper.cjs")]
        );
        let callers: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| {
                let source = if let Some(symbol) = graph.symbols.get(edge.source as usize) {
                    symbol.file as usize
                } else {
                    edge.source as usize - graph.symbols.len()
                };
                graph.files[source].path.as_str()
            })
            .collect();
        assert_eq!(callers, ["esm.mjs", "explicit.cjs"]);
        Ok(())
    }

    #[test]
    fn commonjs_directory_spelling_never_selects_a_file_sibling() -> std::io::Result<()> {
        use crate::domain::graph::EdgeKind;
        use crate::infra::testdir::TestDir;
        let root = TestDir::new("js-trailing-slash")?;
        root.write("index.js", "module.exports = function rootFactory() {};")?;
        root.write("nested.js", "module.exports = function decoy() {};")?;
        root.write(
            "nested/index.js",
            "module.exports = function directory() {};",
        )?;
        root.write(
            "nested/child/use.js",
            r#"const make = require('../../');
const inner = require('../');
const outside = require('../../../');
make();
inner();
outside();"#,
        )?;
        root.write("client.cjs", "const run = require('./nested/'); run();")?;
        let graph = super::super::tests::graph_of(root.path())?;
        let mut calls: Vec<_> = graph
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| (e.line, graph.symbols[e.target as usize].name.as_str()))
            .collect();
        calls.sort_unstable();
        assert_eq!(
            calls,
            [(1, "directory"), (4, "rootFactory"), (5, "directory")]
        );
        Ok(())
    }

    #[test]
    fn commonjs_parent_directory_forwards_a_callable_to_a_named_test() -> std::io::Result<()> {
        use crate::domain::graph::EdgeKind;
        use crate::infra::testdir::TestDir;

        let root = TestDir::new("javascript-commonjs-directory-test")?;
        root.write("index.js", "module.exports = require('./lib/factory');\n")?;
        root.write("lib/factory.js", "module.exports = function build() {};\n")?;
        root.write(
            "test/application.js",
            "var factory = require('..')\nit('uses the factory', function () { factory(); return process.env.MODE; })\n",
        )?;
        root.write("helper/index.cjs", "exports.work = function work() {};\n")?;
        root.write(
            "test/static.js",
            "import factory from '..';\nexport function call() { factory(); }\n",
        )?;
        root.write(
            "client.cjs",
            "const helper = require('./helper');\nhelper.work();\n",
        )?;
        let graph = super::super::tests::graph_of(root.path())?;
        let imports: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Imports)
            .map(|edge| {
                let symbols = graph.symbols.len();
                (
                    graph.files[edge.source as usize - symbols].path.as_str(),
                    graph.files[edge.target as usize - symbols].path.as_str(),
                )
            })
            .collect();
        assert!(imports.contains(&("test/application.js", "index.js")));
        // A bundler reads `..` like `../nested`: both name the index of a directory.
        assert!(imports.contains(&("test/static.js", "index.js")));
        assert!(!imports.contains(&("client.cjs", "helper/index.cjs")));
        let tests: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Tests)
            .map(|edge| {
                let source = &graph.symbols[edge.source as usize];
                let target = &graph.symbols[edge.target as usize];
                (
                    source.name.as_str(),
                    graph.files[source.file as usize].path.as_str(),
                    graph.files[target.file as usize].path.as_str(),
                    target.name.as_str(),
                )
            })
            .collect();
        // A default import of a CommonJS module is its `module.exports`.
        assert_eq!(
            tests,
            [
                (
                    "uses the factory",
                    "test/application.js",
                    "lib/factory.js",
                    "build"
                ),
                ("call", "test/static.js", "lib/factory.js", "build"),
            ]
        );
        Ok(())
    }
}
