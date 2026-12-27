//! What a server starts: systemd units with their drop-ins and crontabs. A unit is a service
//! symbol that `runs` the program of each `Exec..=` line and the units it needs, and that
//! `references` its environment files and the paths among its arguments. A timer runs the unit it
//! starts, a crontab job its command.
//!
//! Paths are those of the host. Relative ones start at the working directory the definition names;
//! without one they stay out, because systemd and cron start elsewhere.

use super::tasks;
use crate::domain::facts::{
    self, Facts, HOST_OPTIONAL, HOST_REQUIRED, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind, Symbol,
    UNIT_NAME,
};
use crate::domain::hash::FastSet;
use crate::domain::name::Name;
use crate::domain::search;

const UNITS: [&str; 6] = [
    ".service", ".timer", ".socket", ".path", ".mount", ".target",
];
/// Folders of installed packages: a program there is no missing part of what an operator wrote.
const SYSTEM: [&str; 7] = [
    "/bin/",
    "/sbin/",
    "/usr/bin/",
    "/usr/sbin/",
    "/usr/lib/",
    "/lib/",
    "/usr/libexec/",
];

/// Whether the file is a unit, whose words then belong to its symbol and need no sections.
pub fn extract(path: &str, text: &str, facts: &mut Facts) -> bool {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let folder = folder.rsplit('/').next().unwrap_or(folder);
    let scope = if is_unit(name) {
        unit(name, name, text, facts)
    } else if let Some(changed) = folder.strip_suffix(".d").filter(|unit| is_unit(unit))
        && name.ends_with(".conf")
    {
        let scope = unit(&format!("{folder}/{name}"), changed, text, facts);
        push(facts, scope, RefKind::Path, changed, UNIT_NAME, 1);
        scope
    } else {
        if folder == "cron.d" || name == "crontab" || name.ends_with(".crontab") {
            crontab(
                folder == "cron.d" || path.ends_with("etc/crontab"),
                text,
                facts,
            );
            unscoped(facts);
        }
        return false;
    };
    unscoped(facts);
    let mut seen = FastSet::default();
    let mut terms = String::new();
    search::for_each_token(text, &mut String::new(), |token| {
        if token.len() >= 3 && seen.insert(token.to_owned()) {
            terms.push(' ');
            terms.push_str(token);
        }
    });
    facts.symbols[scope as usize].terms = terms.trim_start().into();
    true
}

/// The general reader of configuration files found the same paths without their meaning.
fn unscoped(facts: &mut Facts) {
    facts
        .refs
        .retain(|reference| reference.kind != RefKind::Path || reference.scope.is_some());
}

fn is_unit(name: &str) -> bool {
    UNITS
        .iter()
        .any(|end| name.len() > end.len() && name.ends_with(end))
}

fn symbol(
    facts: &mut Facts,
    kind: SymKind,
    name: &str,
    signature: &str,
    line: u32,
    end: u32,
) -> u32 {
    facts.symbols.push(Symbol {
        kind: Some(kind),
        name: name.into(),
        line,
        end_line: end.max(line),
        signature: facts::clip_space(signature, 160).into(),
        exported: true,
        flags: facts::FLAG_ENTRY,
        ..Symbol::default()
    });
    (facts.symbols.len() - 1) as u32
}

fn push(facts: &mut Facts, scope: u32, kind: RefKind, name: &str, qualifier: &str, line: u32) {
    // `%i` and `$HOME` are known at the start only.
    if name.is_empty() || name.contains(['%', '$', '*', '?', '{']) {
        return;
    }
    let known = facts
        .refs
        .iter()
        .any(|other| other.scope == Some(scope) && other.name == name && other.line == line);
    if !known {
        facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: (!qualifier.is_empty()).then(|| Name::from(qualifier)),
            scope: Some(scope),
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }
}

/// `name` is the symbol, `unit` the unit that it defines or changes.
fn unit(name: &str, unit: &str, text: &str, facts: &mut Facts) -> u32 {
    let lines = statements(text);
    let value = |wanted: &str| {
        lines.iter().rev().find_map(|(_, statement)| {
            let (key, value) = statement.split_once('=')?;
            (key.trim() == wanted).then(|| value.trim())
        })
    };
    let kind = unit.rsplit('.').next().unwrap_or("unit");
    let signature = if name == unit {
        match value("Description") {
            Some(description) => format!("{kind} {name}: {description}"),
            None => format!("{kind} {name}"),
        }
    } else {
        // An empty assignment drops what the unit says; other settings are added to it.
        let mut replaced: Vec<&str> = lines
            .iter()
            .filter_map(|(_, statement)| statement.strip_suffix('='))
            .map(str::trim)
            .collect();
        replaced.dedup();
        if replaced.is_empty() {
            format!("drop-in of {unit}")
        } else {
            format!("drop-in of {unit}, replaces {}", replaced.join(", "))
        }
    };
    let end = text.lines().count() as u32;
    let scope = symbol(facts, SymKind::Svc, name, &signature, 1, end);
    let directory = value("WorkingDirectory")
        .map(|path| path.trim_start_matches('-'))
        .filter(|path| path.starts_with('/'));
    let mut starts = None;
    for (line, statement) in &lines {
        let Some((key, value)) = statement.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "ExecStart" | "ExecStartPre" | "ExecStartPost" | "ExecReload" | "ExecStop"
            | "ExecStopPost" | "ExecCondition" => {
                // `-` allows a failure; `@`, `:`, `+` and `!` change how it is started.
                let command = value.trim_start_matches(['-', '@', ':', '+', '!']);
                program(facts, scope, command, directory, *line);
            }
            "EnvironmentFile" => {
                let file = value.trim_start_matches('-');
                // systemd wants an absolute path; a relative one can only mean a file beside.
                let qualifier = if !file.starts_with('/') {
                    ""
                } else if file.len() < value.len() {
                    HOST_OPTIONAL
                } else {
                    HOST_REQUIRED
                };
                push(facts, scope, RefKind::Path, file, qualifier, *line);
            }
            "Requires" | "Requisite" | "Wants" | "BindsTo" => {
                for other in value.split_whitespace().filter(|other| is_unit(other)) {
                    push(facts, scope, RefKind::Run, other, UNIT_NAME, *line);
                }
            }
            "Unit" => starts = Some((value, *line)),
            _ => {}
        }
    }
    // `backup.timer` starts `backup.service` where it names no other unit.
    if name == unit
        && let Some((stem, "timer" | "path" | "socket")) = unit.rsplit_once('.')
    {
        let implied = format!("{stem}.service");
        let (other, line) = starts.unwrap_or((&implied, 1));
        push(facts, scope, RefKind::Run, other, UNIT_NAME, line);
    }
    scope
}

/// Lines with their continuations, without comments.
fn statements(text: &str) -> Vec<(u32, String)> {
    let mut found: Vec<(u32, String)> = Vec::new();
    let mut open = false;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let part = line.strip_suffix('\\').unwrap_or(line);
        match found.last_mut().filter(|_| open) {
            Some((_, statement)) => {
                statement.push(' ');
                statement.push_str(part);
            }
            None => found.push((index as u32 + 1, part.to_owned())),
        }
        open = line.ends_with('\\');
    }
    found
}

/// Words of a command line; quotes keep spaces.
fn words(command: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut quote = None;
    let mut start = None;
    for (at, ch) in command.char_indices() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (None, '"' | '\'') => {
                quote = Some(ch);
                start.get_or_insert(at);
            }
            (None, _) if ch.is_whitespace() => {
                if let Some(start) = start.take() {
                    found.push(&command[start..at]);
                }
            }
            _ => {
                start.get_or_insert(at);
            }
        }
    }
    found.extend(start.map(|start| &command[start..]));
    found
        .into_iter()
        .map(|word| word.trim_matches(['"', '\'']))
        .collect()
}

fn absolute(path: &str, directory: Option<&str>) -> Option<String> {
    if path.starts_with('/') {
        return Some(path.to_owned());
    }
    let path = path.strip_prefix("./").unwrap_or(path);
    directory.map(|directory| format!("{}/{path}", directory.trim_end_matches('/')))
}

/// The program by its path, the script an interpreter gets and the paths among the arguments.
fn program(facts: &mut Facts, scope: u32, command: &str, directory: Option<&str>, line: u32) {
    let words = words(command);
    let Some((&first, arguments)) = words.split_first() else {
        return;
    };
    let name = first.rsplit('/').next().unwrap_or(first);
    if matches!(name, "sh" | "bash" | "dash")
        && let [option, script, ..] = arguments
        && option.starts_with('-')
        && option.ends_with('c')
    {
        shell(facts, scope, script, directory, line);
        return;
    }
    let script = tasks::invoked_script(name, first, arguments).filter(|script| *script != first);
    // An interpreter is no part of the service, its script is.
    if first.starts_with('/') && script.is_none() {
        let installed = SYSTEM.iter().any(|folder| first.starts_with(folder));
        let qualifier = if installed {
            HOST_OPTIONAL
        } else {
            HOST_REQUIRED
        };
        push(facts, scope, RefKind::Run, first, qualifier, line);
    }
    if let Some(path) = script.and_then(|script| absolute(script, directory)) {
        push(facts, scope, RefKind::Run, &path, HOST_REQUIRED, line);
    }
    for argument in arguments {
        let value = argument
            .split_once('=')
            .map_or(*argument, |(_, value)| value);
        let file = value.rsplit('/').next().unwrap_or(value);
        let named = file
            .rsplit_once('.')
            .is_some_and(|(stem, end)| !stem.is_empty() && end.starts_with(char::is_alphabetic));
        // `host.name` and `module.attr` look like files without a folder.
        if Some(value) != script
            && !value.starts_with('-')
            && value.contains('/')
            && !value.contains("://")
            && (named || value.starts_with('/'))
            && let Some(path) = absolute(value, directory)
        {
            push(facts, scope, RefKind::Path, &path, HOST_OPTIONAL, line);
        }
    }
}

/// A shell command, from the folder of a leading `cd`.
fn shell(facts: &mut Facts, scope: u32, command: &str, directory: Option<&str>, line: u32) {
    let mut directory = directory;
    for step in command.split("&&").flat_map(|step| step.split(';')) {
        let step = step.split(" >").next().unwrap_or(step).trim();
        if let Some(folder) = step.strip_prefix("cd ") {
            directory =
                Some(folder.trim().trim_matches(['"', '\''])).filter(|f| f.starts_with('/'));
        } else if !step.contains(['|', '`', '(']) {
            program(facts, scope, step, directory, line);
        }
    }
}

/// `0 3 * * * root /opt/backup.sh`; only the tables of the system name a user.
fn crontab(with_user: bool, text: &str, facts: &mut Facts) {
    for (line, statement) in statements(text) {
        let starts = |ch: char| ch.is_ascii_digit() || "*@".contains(ch);
        if !statement.starts_with(starts) {
            continue;
        }
        let fields = if statement.starts_with('@') { 1 } else { 5 };
        let mut rest = statement.as_str();
        let mut time = "";
        for field in 0..fields + usize::from(with_user) {
            let Some((_, after)) = rest.trim_start().split_once(char::is_whitespace) else {
                return;
            };
            rest = after;
            if field + 1 == fields {
                time = statement[..statement.len() - rest.len()].trim();
            }
        }
        let command = rest.trim_start();
        let before = facts.refs.len();
        let scope = symbol(
            facts,
            SymKind::Task,
            "cron",
            &format!("cron {time}"),
            line,
            line,
        );
        shell(facts, scope, command, None, line);
        // Named by the first program that belongs to the operator, else by the command.
        let own = facts.refs[before..]
            .iter()
            .find(|reference| reference.kind == RefKind::Run)
            .map(|reference| reference.name.as_str().to_owned());
        let first = own.unwrap_or_else(|| words(command).first().copied().unwrap_or("").to_owned());
        let name = first.rsplit('/').next().unwrap_or(&first);
        if !name.is_empty() {
            facts.symbols[scope as usize].name = name.into();
        }
    }
}
