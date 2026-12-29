//! Use cases: one per command.

pub mod error;
pub mod indexes;
pub mod install;
pub mod progress;
pub mod query;
pub mod refresh;
pub mod update;
pub mod workspace;

use std::path::Path;

use crate::cli::{CommandName, Invocation};
use crate::infra::former_name;
use error::AppError;
use refresh::Mode;
use workspace::Workspace;

/// Result lines of `install` and `update`: on a live terminal the progress lines already showed
/// every step, so only `!` notices (PATH remediation, conflicts) and the update summary remain.
fn result_lines(progress: &progress::Progress, out: String) -> String {
    if !progress.is_live() {
        return out;
    }
    out.lines()
        .filter(|line| {
            line.starts_with('!')
                || line.starts_with("updated ")
                || line.starts_with("update available")
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

/// Runs a command that needs the index and returns its stdout text.
pub fn run(invocation: &Invocation) -> Result<String, AppError> {
    let options = &invocation.options;
    match invocation.command {
        CommandName::Version => return Ok(version()),
        CommandName::Install => {
            let home = install::home()?;
            let mut progress = progress::Progress::stderr();
            let options = install::Options {
                binary: !options.skill_only,
                link: !options.no_link,
            };
            let out = install::install(&home, options, &mut progress)?;
            return Ok(result_lines(&progress, out));
        }
        CommandName::Update => {
            let mut progress = progress::Progress::stderr();
            let out = update::update(options.check, &mut progress)?;
            return Ok(result_lines(&progress, out));
        }
        CommandName::Ls => return indexes::list(options),
        CommandName::Clean => return indexes::clean(options, &invocation.args),
        _ => {}
    }
    crate::infra::memory_limit::watch();
    let workspace = Workspace::resolve(&invocation.options)?;
    let mode = if options.read_only && invocation.command != CommandName::Index {
        Mode::ReadOnly
    } else {
        Mode::Write
    };
    let _pin = indexes::open_slot(&workspace, mode)?;
    let report = refresh::refresh(&workspace, mode)?;
    let index = open_index(&workspace, mode)?;
    if mode == Mode::Write {
        let renewed = workspace.store.mark_used();
        if (report.rebuilt || renewed)
            && let Some(base) = &workspace.default_base
        {
            indexes::maintain(base, &workspace.store.dir, &workspace.root);
        }
    }
    match invocation.command {
        CommandName::Index => Ok(format!(
            "files {} changed {} deleted {}\n",
            report.files, report.changed, report.deleted
        )),
        CommandName::Help
        | CommandName::Version
        | CommandName::Install
        | CommandName::Update
        | CommandName::Ls
        | CommandName::Clean => Ok(String::new()),
        command => {
            let filter = query::Filter::new(options)?;
            run_query(
                &index,
                &filter,
                command,
                &invocation.args,
                options,
                &workspace,
            )
        }
    }
}

/// A search miss says what was searched, so the agent knows what it does and does not prove.
fn with_coverage(message: String, note: Option<String>) -> String {
    match note {
        Some(note) => format!("{message}\n{note}"),
        None => message,
    }
}

fn no_match(terms: &str) -> String {
    format!(
        "no match for '{terms}' in selected indexed names, signatures, docs and body words; rg checks exact text"
    )
}

/// Opens the derived image and, only for writable operations, repairs it once from facts.
/// Under `--read-only` a missing or invalid image needs a rebuild, so it is stale (exit 5).
fn open_index(workspace: &Workspace, mode: Mode) -> Result<query::Index, AppError> {
    match query::open(&workspace.store) {
        Ok(index) => Ok(index),
        Err(AppError::Invalid(_)) if mode == Mode::Write => {
            refresh::rederive(workspace)?;
            query::open(&workspace.store)
        }
        Err(AppError::Invalid(_)) => Err(AppError::Stale("index corrupt; run 'silphscope index'")),
        Err(error) => Err(error),
    }
}

fn run_query(
    index: &query::Index,
    filter: &query::Filter,
    command: CommandName,
    args: &[String],
    options: &crate::cli::Options,
    workspace: &Workspace,
) -> Result<String, AppError> {
    let root = workspace.root.as_path();
    let json = options.json;
    let budget = |default: usize| options.budget.unwrap_or(default);
    let ambiguity = budget(query::names::AMBIGUITY_BUDGET).min(query::names::AMBIGUITY_BUDGET);
    // `/work/app/src/a.rs:3` as editors and tools print it.
    let inside: Vec<String>;
    let args = if args.iter().any(|name| name.starts_with('/')) {
        inside = args
            .iter()
            .map(|name| {
                let below = Path::new(name).strip_prefix(root).ok();
                below
                    .and_then(Path::to_str)
                    .filter(|below| !below.is_empty())
                    .map_or_else(|| name.clone(), str::to_owned)
            })
            .collect();
        inside.as_slice()
    } else {
        args
    };
    match command {
        CommandName::Map => Ok(query::map::render(
            index,
            filter,
            root,
            &workspace.root.file_name().map_or_else(
                || "root".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            ),
            json,
            budget(2500),
        )),
        CommandName::Find => {
            let terms = args.join(" ");
            let hits = query::find::search(index, filter, &terms);
            // A field is no symbol, so no hit carries its name.
            let fields = searched_fields(index, filter, &terms, json);
            let answer = query::find::render_answer(
                index,
                filter,
                root,
                &hits,
                &terms,
                json,
                budget(600).saturating_sub(fields.len().div_ceil(query::output::BYTES_PER_TOKEN)),
            );
            if hits.is_empty() && fields.is_empty() && answer.is_empty() {
                return Err(AppError::NoMatch(with_coverage(
                    no_match(&terms),
                    query::lookup_coverage(index, filter),
                )));
            }
            Ok(fields + &answer)
        }
        CommandName::Show => {
            // Several names share the budget; one that is missing never hides the others.
            let share = budget(1200 * args.len().min(4)) / args.len();
            let mut cards = Vec::new();
            let mut missing = Vec::new();
            for name in args {
                match show_one(index, filter, name, options, workspace, share) {
                    Err(error) if args.len() == 1 => return Err(error),
                    Ok(card) | Err(AppError::Ambiguous(card)) => cards.push(card),
                    Err(AppError::NoMatch(message)) => missing.push(message),
                    Err(error) => return Err(error),
                }
            }
            if cards.is_empty() {
                return Err(AppError::NoMatch(missing.join("\n")));
            }
            cards.extend(missing.iter().map(|message| query::notice(message, json)));
            Ok(cards.concat())
        }
        CommandName::Impact => {
            // `--exact` shows no co-change: history is an inference and needs no git run.
            let history = (!filter.exact)
                .then(|| impact_history(root, &workspace.store, options.read_only))
                .flatten();
            let impact = query::impact::ImpactOptions {
                root,
                store: &workspace.store,
                depth: options.depth.unwrap_or(3),
                all: options.all,
                json,
                budget: budget(1500),
                history: history.as_ref(),
            };
            if options.diff {
                if args.len() > 1 {
                    return Err(AppError::Invalid(
                        "impact --diff takes at most one REV".to_owned(),
                    ));
                }
                let rev = args.first().map_or("HEAD", String::as_str);
                return match query::impact::render_diff(index, filter, rev, &impact) {
                    Err(AppError::RecoverFacts(_)) if options.read_only => Err(AppError::Stale(
                        "index facts damaged; run 'silphscope index'",
                    )),
                    Err(AppError::RecoverFacts(_)) => {
                        refresh::rederive(workspace)?;
                        let recovered = open_index(workspace, Mode::Write)?;
                        query::impact::render_diff(&recovered, filter, rev, &impact)
                    }
                    result => result,
                };
            }
            if args.is_empty() {
                return Err(AppError::Invalid(
                    "impact needs NAME... or --diff [REV]".to_owned(),
                ));
            }
            let targets = match query::impact::named(index, filter, args, json, ambiguity) {
                Err(AppError::NoMatch(message)) => {
                    let card = match args {
                        [name] => field_card(index, filter, root, name, options, impact.budget),
                        _ => None,
                    };
                    return card.unwrap_or(Err(AppError::NoMatch(message)));
                }
                targets => targets?,
            };
            let (note, budget) = query::closing_notes(
                index,
                filter,
                Some(root),
                args,
                &targets,
                json,
                impact.budget,
            );
            let answer = |all: bool, budget: usize| {
                let impact = query::impact::ImpactOptions {
                    all,
                    budget,
                    ..impact
                };
                query::impact::render_names(index, filter, &targets, &impact)
            };
            Ok(query::with_rest(json, budget, options.all, answer) + &note)
        }
        CommandName::Audit => {
            let history = audit_history(root, &workspace.store, options.read_only);
            Ok(query::audit::render(
                index,
                filter,
                root,
                history.as_ref(),
                options.all,
                json,
                budget(2000),
            ))
        }
        CommandName::Path => {
            let nodes = |name: &String| {
                query::names::resolve_overloads(index, filter, name, json, ambiguity)
            };
            let (from, to) = (nodes(&args[0])?, nodes(&args[1])?);
            let ends = [from.as_slice(), to.as_slice()].concat();
            let (note, budget) =
                query::closing_notes(index, filter, None, args, &ends, json, budget(400));
            let mut without: Vec<u32> = Vec::new();
            for name in &options.without {
                without.extend(nodes(name)?);
            }
            let ends = query::path::Ends { from, to, without };
            match query::path::render(index, filter, root, &ends, json, budget) {
                Some(path) => Ok(path + &note),
                None => {
                    // Only a route that exists can depend on a name.
                    let passes = !ends.without.is_empty()
                        && query::path::shortest(index, filter, &ends.from, &ends.to, &[], false)
                            .is_some();
                    let without = match passes {
                        true => format!(" without '{}'", options.without.join("', '")),
                        false => String::new(),
                    };
                    Err(AppError::NoMatch(format!(
                        "no path from '{}' to '{}'{without}\n{note}",
                        args[0], args[1]
                    )))
                }
            }
        }
        CommandName::Index
        | CommandName::Ls
        | CommandName::Clean
        | CommandName::Help
        | CommandName::Version
        | CommandName::Install
        | CommandName::Update => Ok(String::new()),
    }
}

/// The card of one NAME: a symbol, a file, an export alias, a field or a setting.
fn show_one(
    index: &query::Index,
    filter: &query::Filter,
    name: &String,
    options: &crate::cli::Options,
    workspace: &Workspace,
    budget: usize,
) -> Result<String, AppError> {
    let root = workspace.root.as_path();
    let json = options.json;
    let ambiguity = budget.min(query::names::AMBIGUITY_BUDGET);
    let card =
        |node: u32, budget: usize| symbol_card(index, filter, name, node, options, root, budget);
    let node = 'node: {
        let asked = query::names::resolve_overloads(index, filter, name, json, ambiguity);
        match asked.map(|found| match found.as_slice() {
            [only] => Ok(*only),
            _ => Err(found),
        }) {
            Ok(Ok(only)) => only,
            Ok(Err(parts)) if query::names::are_companions(index, &parts) => {
                let cards = parts.iter().map(|&part| card(part, budget / 2));
                return Ok(cards.collect());
            }
            Ok(Err(overloads)) => {
                return Ok(overloads_card(
                    index, filter, name, &overloads, options, root, budget,
                ));
            }
            Err(AppError::NoMatch(message)) => {
                match query::names::export_alias(index, filter, name, json, ambiguity) {
                    Err(AppError::NoMatch(_)) => {
                        if let Some(card) = field_card(index, filter, root, name, options, budget) {
                            return card;
                        }
                        if let Some(card) = query::setting(index, filter, root, name, json, budget)
                        {
                            return Ok(card);
                        }
                        let folded = query::names::in_any_case(index, filter, name);
                        if !folded.is_empty() {
                            break 'node query::names::resolve_candidates(
                                index, name, json, ambiguity, folded,
                            )?;
                        }
                        return Err(AppError::NoMatch(with_coverage(
                            message,
                            query::lookup_coverage(index, filter),
                        )));
                    }
                    resolved => resolved?,
                }
            }
            Err(error) => return Err(error),
        }
    };
    Ok(card(node, budget))
}

/// The card of one symbol or file with what is worth knowing about the answer.
fn symbol_card(
    index: &query::Index,
    filter: &query::Filter,
    name: &String,
    node: u32,
    options: &crate::cli::Options,
    root: &Path,
    budget: usize,
) -> String {
    let json = options.json;
    let (note, budget) = {
        let names = std::slice::from_ref(name);
        query::closing_notes(index, filter, Some(root), names, &[node], json, budget)
    };
    let card = |all: bool, budget: usize| {
        let show = query::show::ShowOptions {
            root,
            depth: options.depth.unwrap_or(1),
            all,
            sites: options.all,
            json,
            budget,
        };
        query::show::render(index, filter, node, name, &show)
    };
    query::with_rest(json, budget, options.all, card) + &note
}

/// One card for all overloads of a NAME.
fn overloads_card(
    index: &query::Index,
    filter: &query::Filter,
    name: &String,
    overloads: &[u32],
    options: &crate::cli::Options,
    root: &Path,
    budget: usize,
) -> String {
    let names = std::slice::from_ref(name);
    let json = options.json;
    let (note, budget) =
        query::closing_notes(index, filter, Some(root), names, overloads, json, budget);
    let card = |all: bool, budget: usize| {
        let show = query::show::ShowOptions {
            root,
            depth: 1,
            all,
            sites: false,
            json,
            budget,
        };
        query::show::overloads::render(index, filter, overloads, &show)
    };
    query::with_rest(json, budget, options.all, card) + &note
}

/// One line per field that a search for one word names.
#[cfg_attr(
    not(any(
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-php",
        feature = "lang-ruby",
        feature = "lang-swift",
        feature = "lang-zig"
    )),
    expect(unused_variables, reason = "no language with fields is built in")
)]
fn searched_fields(
    index: &query::Index,
    filter: &query::Filter,
    terms: &str,
    json: bool,
) -> String {
    #[cfg(any(
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-php",
        feature = "lang-ruby",
        feature = "lang-swift",
        feature = "lang-zig"
    ))]
    {
        let fields = query::fields::named(index, filter, terms);
        if !fields.is_empty() {
            return query::fields::render_choice(
                index,
                &fields,
                json,
                query::names::AMBIGUITY_BUDGET,
            );
        }
    }
    String::new()
}

/// The card of a field, which is no symbol: declaration, writers and readers.
#[cfg_attr(
    not(any(
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-php",
        feature = "lang-ruby",
        feature = "lang-swift",
        feature = "lang-zig"
    )),
    expect(unused_variables, reason = "no language with fields is built in")
)]
fn field_card(
    index: &query::Index,
    filter: &query::Filter,
    root: &Path,
    name: &str,
    options: &crate::cli::Options,
    budget: usize,
) -> Option<Result<String, AppError>> {
    #[cfg(any(
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-php",
        feature = "lang-ruby",
        feature = "lang-swift",
        feature = "lang-zig"
    ))]
    match query::fields::lookup(index, filter, root, name).as_slice() {
        [] => {}
        [field] => {
            let card = |all: bool, budget: usize| {
                query::fields::render(index, filter, root, field, all, options.json, budget)
            };
            return Some(Ok(query::with_rest(
                options.json,
                budget,
                options.all,
                card,
            )));
        }
        several => {
            let budget = budget.min(query::names::AMBIGUITY_BUDGET);
            return Some(Err(AppError::Ambiguous(query::fields::render_choice(
                index,
                several,
                options.json,
                budget,
            ))));
        }
    }
    None
}

/// Git history analyses cached by HEAD and analysis version; computed from the last 1000
/// non-merge commits on a miss and stored unless read-only. `None` without git.
/// History for `impact`: read-only never computes it, a cache miss then simply has no hints.
fn impact_history(
    root: &std::path::Path,
    store: &crate::infra::store::Store,
    read_only: bool,
) -> Option<crate::domain::history::History> {
    if read_only {
        let head = crate::infra::git::head(root)?;
        return store.read_history(&history_key(&head)?);
    }
    audit_history(root, store, false)
}

fn history_key(head: &crate::infra::git::HistoryHead) -> Option<String> {
    // Older entries can contain a synthetic root from a formerly shallow clone.
    (!head.shallow).then(|| format!("3:{}", head.id))
}

fn audit_history(
    root: &std::path::Path,
    store: &crate::infra::store::Store,
    read_only: bool,
) -> Option<crate::domain::history::History> {
    let head = crate::infra::git::head(root)?;
    let key = history_key(&head);
    if let Some(history) = key.as_deref().and_then(|key| store.read_history(key)) {
        return Some(history);
    }
    let commits = crate::infra::git::history(root, &head, 1000)?;
    let history = crate::domain::history::analyze(&commits, head.shallow);
    if !read_only
        && let Some(key) = key
        && let Ok(_lock) =
            crate::infra::lock::WriterLock::acquire(&store.dir, crate::infra::lock::WAIT)
    {
        let _ = store.write_history(&key, &history);
    }
    Some(history)
}

/// Binary version, index format and installed skill version; a mismatch adds one notice line.
fn version() -> String {
    let mut out = format!(
        "{} {}\nindex format {}\n",
        std::env::current_exe().map_or(env!("CARGO_PKG_NAME"), |exe| former_name::reported(&exe)),
        install::VERSION,
        crate::infra::store::container::FORMAT_VERSION
    );
    if let Ok(home) = install::home() {
        match install::installed_version(&home) {
            Some(skill) => out.push_str(&format!("skill {skill}\n")),
            None => out.push_str("skill not installed\n"),
        }
        out.push_str(&install::mismatch_line(&home));
    }
    out
}

#[cfg(test)]
mod tests {
    #[allow(dead_code)]
    mod support {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/mod.rs"));
    }

    use std::error::Error;
    use std::fs;

    use super::audit_history;
    use crate::domain::history::History;
    use crate::infra::{git, store::Store, testdir::TestDir};

    #[test]
    fn history_test_does_not_inherit_a_foreign_git_repository() -> Result<(), Box<dyn Error>> {
        let fixture = TestDir::new("history-foreign-environment")?;
        let foreign = fixture.path().join("foreign");
        fs::create_dir(&foreign)?;
        let initialized = support::command("git", fixture.path())
            .args(["init", "-q"])
            .arg(&foreign)
            .status()?;
        assert!(initialized.success());
        let configuration = foreign.join(".git/config");
        let before = fs::read(&configuration)?;
        let index = foreign.join("foreign-index");
        let output = support::command(std::env::current_exe()?, fixture.path())
            .args([
                "--exact",
                "app::tests::audit_recomputes_old_history_cache_without_writing_in_read_only_mode",
            ])
            .env("GIT_DIR", foreign.join(".git"))
            .env("GIT_WORK_TREE", &foreign)
            .env("GIT_INDEX_FILE", &index)
            .output()?;
        assert!(!index.exists(), "foreign Git index was created");
        assert_eq!(fs::read(configuration)?, before);
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[test]
    fn audit_recomputes_old_history_cache_without_writing_in_read_only_mode()
    -> Result<(), Box<dyn Error>> {
        let foreign_git = std::env::vars_os().any(|(name, value)| {
            let name = name.to_string_lossy();
            match name.as_ref() {
                "GIT_CONFIG_GLOBAL" => value != "/dev/null",
                "GIT_CONFIG_NOSYSTEM" => value != "1",
                _ => name.starts_with("GIT_"),
            }
        });
        let configured = std::env::var_os("GIT_CONFIG_GLOBAL").is_some_and(|v| v == "/dev/null")
            && std::env::var_os("GIT_CONFIG_NOSYSTEM").is_some_and(|v| v == "1");
        if std::env::var_os("SILPHSCOPE_HISTORY_TEST_CHILD").is_none() || foreign_git || !configured
        {
            let fixture = TestDir::new("history-isolated-child")?;
            let output = support::command(std::env::current_exe()?, fixture.path())
                .args(["--exact", "app::tests::audit_recomputes_old_history_cache_without_writing_in_read_only_mode"])
                .env("SILPHSCOPE_HISTORY_TEST_CHILD", "1")
                .output()?;
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }
        let dir = TestDir::new("history-cache-version")?;
        let root = dir.path().join("repo");
        dir.write("repo/ü.go", "package sample\nfunc One() {}\n")?;
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &["commit", "-q", "-m", "initial"],
        ] {
            let status = support::command("git", dir.path())
                .arg("-C")
                .arg(&root)
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .status()?;
            assert!(status.success(), "git {args:?}");
        }
        let store = Store::new(dir.path().join("index"));
        fs::create_dir_all(&store.dir)?;
        let head = git::head(&root).ok_or("missing HEAD")?;
        store.write_history(&head.id, &History::default())?;
        let before = fs::read(store.dir.join("git"))?;
        let history = audit_history(&root, &store, true).ok_or("missing read-only history")?;
        assert_eq!(history.churn.get("ü.go"), Some(&1));
        assert_eq!(fs::read(store.dir.join("git"))?, before);
        let history = audit_history(&root, &store, false).ok_or("missing writable history")?;
        assert_eq!(history.churn.get("ü.go"), Some(&1));
        assert_ne!(fs::read(store.dir.join("git"))?, before);
        Ok(())
    }
}
