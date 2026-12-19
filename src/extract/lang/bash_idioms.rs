//! Bash facts that need the text around a proven command: `source` paths behind variables, Bats
//! `load`, and functions called through a command wrapper (`run f`, `try f`). One text pass for
//! the fast skim and the grammar path, so both give the same facts.

use std::borrow::Cow;

use crate::domain::facts::{
    BASH_ARGUMENT, BASH_WRAPPED_POSITIONS as WRAPPED_POSITIONS, COMPUTED_SOURCE, Facts, Import,
    NO_BYTE, Ref, RefKind, SymKind, bash_wrapper_flag,
};

/// Text after a command name searched for its arguments: an unclosed quote must not read the rest
/// of the file once per command.
const MAX_COMMAND_BYTES: usize = 4096;
/// Nesting of `DIR="$(cd "$OTHER" && pwd)"` assignments followed to the script's directory.
const MAX_DIRECTORY_STEPS: usize = 4;

/// Blanks the backslash of `\.` at the start of a command line. Bash reads `\. file` as `. file`;
/// the grammar glues the word onto the previous line's command and loses the import. Offsets and
/// lines stay unchanged; `None` when the source has no such line.
pub fn unescape_source_commands(source: &[u8]) -> Option<Vec<u8>> {
    let mut rewritten: Option<Vec<u8>> = None;
    for at in memchr::memmem::find_iter(source, b"\\.") {
        let spaced = matches!(source.get(at + 2), Some(b' ' | b'\t'));
        let before = source[..at]
            .iter()
            .rposition(|byte| !matches!(byte, b' ' | b'\t'));
        let opens_line =
            before.is_none_or(|end| source[end] == b'\n' && (end == 0 || source[end - 1] != b'\\'));
        if spaced && opens_line {
            rewritten.get_or_insert_with(|| source.to_vec())[at] = b' ';
        }
    }
    rewritten
}

/// Completes the parsed facts of one shell file.
pub fn complete(source: &str, facts: &mut Facts, builtin: fn(&str) -> bool) {
    // `\name` skips aliases only: it still calls the function.
    facts.refs.retain_mut(|reference| {
        let Some(name) = reference.name.strip_prefix('\\').map(str::to_owned) else {
            return true;
        };
        reference.name = name.into();
        if reference.byte != NO_BYTE {
            reference.byte += 1;
        }
        !builtin(&reference.name)
    });
    resolve_source_paths(source, facts);
    let mut found: Vec<Ref> = Vec::new();
    let mut loads: Vec<Import> = Vec::new();
    let local = |facts: &Facts, name: &str| facts.symbols.iter().any(|s| *s.name == *name);
    for reference in &facts.refs {
        if reference.kind != RefKind::Call
            || reference.byte == NO_BYTE
            || reference.qualifier.is_some()
        {
            continue;
        }
        let name = reference.name.as_str();
        let Some(rest) = source
            .get(reference.byte as usize..)
            .and_then(|text| text.strip_prefix(name))
        else {
            continue;
        };
        let (words, complete) = arguments(rest, matches!(name, "run" | "bats_pipe"));
        if name == "load" && !local(facts, name) {
            if let Some(word) = words.first() {
                loads.extend(load_import(source, word, reference.line));
            }
            continue;
        }
        // Keep real argument positions for locally defined wrappers. Only a
        // validated command position may also use implicit Bats dispatch.
        let run = if name == "run" {
            run_command(&words)
        } else {
            None
        };
        let pipe = if name == "bats_pipe" {
            Some(0)
        } else {
            run.filter(|&i| unquoted(words[i]) == "bats_pipe")
                .map(|i| i + 1)
        };
        let stages = pipe
            .filter(|_| complete)
            .and_then(|start| pipe_stages(&words, start))
            .unwrap_or_default();
        let mut stages = stages.into_iter().peekable();
        let mut previous = reference.byte as usize;
        let mut line = reference.line;
        for (position, word) in words.iter().enumerate() {
            let dispatch = if stages.next_if_eq(&position).is_some() {
                if name == "run" {
                    "run bats_pipe"
                } else {
                    "bats_pipe stage"
                }
            } else if run == Some(position) {
                "run command"
            } else if position < WRAPPED_POSITIONS {
                name
            } else {
                continue;
            };
            let argument = unquoted(word);
            if !function_name(argument) || builtin(argument) {
                continue;
            }
            let before = word.as_ptr() as usize - source.as_ptr() as usize;
            line += memchr::memchr_iter(b'\n', &source.as_bytes()[previous..before]).count() as u32;
            previous = before;
            found.push(Ref {
                kind: RefKind::Call,
                name: argument.into(),
                qualifier: Some(format!("{BASH_ARGUMENT}{dispatch}").into()),
                scope: reference.scope,
                line,
                arity: u8::try_from(position).unwrap_or(u8::MAX),
                byte: u32::try_from(before).unwrap_or(NO_BYTE),
            });
        }
    }
    facts.refs.extend(found);
    facts.imports.extend(loads);
    mark_wrappers(source, facts);
}

/// Rewrites every `source` path with an expansion: below the script's own directory it becomes a
/// plain relative path, below an unknown base it keeps its literal tail, otherwise it is dropped.
fn resolve_source_paths(source: &str, facts: &mut Facts) {
    facts.imports.retain_mut(|import| {
        if !import.spec.contains(['$', '`']) {
            return true;
        }
        match source_path(source, &import.spec) {
            Some(spec) => {
                import.spec = spec.into();
                true
            }
            None => false,
        }
    });
}

/// `load NAME` of a Bats file: `NAME.bash` or `NAME` next to it.
fn load_import(source: &str, word: &str, line: u32) -> Option<Import> {
    let path = if word.contains(['$', '`']) {
        source_path(source, word)?
    } else {
        unquoted(word).to_owned()
    };
    let named = path.rsplit('/').next().is_some_and(|name| !name.is_empty());
    named.then(|| Import {
        spec: if path.ends_with(".bash") || path.ends_with(".sh") {
            path
        } else {
            format!("{path}.bash")
        }
        .into(),
        line,
        ..Import::default()
    })
}

fn source_path(source: &str, word: &str) -> Option<String> {
    let word = word.replace('"', "");
    let (base, tail) = split_base(&word)?;
    let tail = tail.trim_start_matches('/');
    if tail.is_empty() || tail.contains(['$', '`', '*', '?', '\'', '{', '(', ' ']) {
        return None;
    }
    Some(match directory(source, base, 0) {
        Some(own) if own.is_empty() => tail.to_owned(),
        Some(own) => format!("{own}/{tail}"),
        None => format!("{COMPUTED_SOURCE}{tail}"),
    })
}

/// Splits a path after its last expansion: `$ROOT/$LIB/a.sh` -> (`$ROOT/$LIB`, `/a.sh`).
fn split_base(word: &str) -> Option<(&str, &str)> {
    let bytes = word.as_bytes();
    let mut end = 0;
    let mut at = 0;
    while at < bytes.len() {
        at = match bytes[at] {
            b'$' => expansion_end(word, at)?,
            b'`' => at + 1 + word[at + 1..].find('`')? + 1,
            _ => {
                at += 1;
                continue;
            }
        };
        end = at;
    }
    let (base, tail) = word.split_at(end);
    tail.starts_with('/').then_some((base, tail))
}

/// Byte after the expansion opening at `at`: `$NAME`, `$1`, `${...}`, `$(...)`.
fn expansion_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let (open, close) = match bytes.get(at + 1)? {
        b'(' => (b'(', b')'),
        b'{' => (b'{', b'}'),
        first if first.is_ascii_alphabetic() || *first == b'_' => {
            let length = bytes[at + 1..]
                .iter()
                .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
                .count();
            return Some(at + 1 + length);
        }
        _ => return Some(at + 1 + text[at + 1..].chars().next()?.len_utf8()),
    };
    let mut depth = 0usize;
    for (offset, byte) in bytes[at + 1..].iter().enumerate() {
        if *byte == open {
            depth += 1;
        } else if *byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(at + 1 + offset + 1);
            }
        }
    }
    None
}

/// Directory a base expression names, relative to the script's own (`""` is its own), or `None`
/// when the text does not prove it.
fn directory(source: &str, expression: &str, step: usize) -> Option<String> {
    if step > MAX_DIRECTORY_STEPS {
        return None;
    }
    let expression: Cow<'_, str> = if expression.contains('"') {
        expression.replace('"', "").into()
    } else {
        expression.into()
    };
    let expression = expression.trim();
    if matches!(
        expression,
        "${BASH_SOURCE%/*}" | "${BASH_SOURCE[0]%/*}" | "${0%/*}"
    ) {
        return Some(String::new());
    }
    if !expression.starts_with('$') {
        return None;
    }
    let end = expansion_end(expression, 0)?;
    let (head, tail) = expression.split_at(end);
    let base = if let Some(command) = head
        .strip_prefix("$(")
        .and_then(|inner| inner.strip_suffix(')'))
    {
        command_directory(source, command.trim(), step)?
    } else {
        let name = head
            .trim_start_matches('$')
            .trim_start_matches('{')
            .trim_end_matches('}');
        directory(source, assignment(source, name)?, step + 1)?
    };
    join(&base, tail)
}

/// `dirname "$0"`, `cd DIR && pwd`, `realpath DIR`.
fn command_directory(source: &str, command: &str, step: usize) -> Option<String> {
    let (name, rest) = command.split_once(char::is_whitespace)?;
    let rest = rest.trim().trim_start_matches("-- ").trim();
    match name {
        "dirname" => {
            if own_script(rest) {
                return Some(String::new());
            }
            join(&directory(source, rest, step + 1)?, "/..")
        }
        "cd" => {
            let (target, then) = rest.split_once("&&")?;
            let target = target
                .split_once('>')
                .map_or(target, |(target, _)| target)
                .trim()
                .trim_start_matches("-P ");
            then.trim_start()
                .starts_with("pwd")
                .then(|| directory(source, target, step + 1))
                .flatten()
        }
        "realpath" => directory(source, rest, step + 1),
        _ => None,
    }
}

/// `$0` and `${BASH_SOURCE[0]}`, also behind `readlink -f` or `realpath`.
fn own_script(text: &str) -> bool {
    let inner = ["$(readlink -f ", "$(realpath "]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix)?.strip_suffix(')'))
        .unwrap_or(text);
    matches!(
        inner.trim(),
        "$0" | "${0}"
            | "$BASH_SOURCE"
            | "${BASH_SOURCE}"
            | "${BASH_SOURCE[0]}"
            | "${BASH_SOURCE[0]:-$0}"
            | "${BASH_SOURCE:-$0}"
    )
}

fn join(base: &str, tail: &str) -> Option<String> {
    let tail = tail.trim_matches('/');
    if tail.contains(['$', '`', '*', '?', ' ']) {
        return None;
    }
    Some(match (base.is_empty(), tail.is_empty()) {
        (_, true) => base.to_owned(),
        (true, false) => tail.to_owned(),
        (false, false) => format!("{base}/{tail}"),
    })
}

/// Value of a variable the file assigns exactly once.
fn assignment<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    let mut value = None;
    for (at, _) in source.match_indices(name) {
        let before = source[..at].bytes().next_back();
        let Some(rest) = source[at + name.len()..].strip_prefix('=') else {
            continue;
        };
        if before.is_some_and(|byte| !matches!(byte, b'\n' | b' ' | b'\t' | b';' | b'(')) {
            continue;
        }
        if value.is_some() {
            return None;
        }
        value = Some(&rest[..word_end(rest)]);
    }
    value
}

/// Bats rejects unsupported options before attempting to execute a command.
fn run_command(words: &[&str]) -> Option<usize> {
    for (index, word) in words.iter().enumerate() {
        match unquoted(word) {
            "!" | "--keep-empty-lines" | "--separate-stderr" => {}
            "--" => return (index + 1 < words.len()).then_some(index + 1),
            flag if flag.starts_with('-') => {
                shell_number(&flag[1..]).filter(|&value| value <= 255)?;
            }
            _ => return Some(index),
        }
    }
    None
}

fn shell_number(digits: &str) -> Option<usize> {
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let base = if digits.starts_with('0') { 8 } else { 10 };
    usize::from_str_radix(digits, base).ok()
}

/// Validate the complete argv before emitting any stage. An expansion can
/// itself supply a separator, change argument count or invalidate the pipe.
fn pipe_stages(words: &[&str], mut index: usize) -> Option<smallvec::SmallVec<[usize; 4]>> {
    let mut status = None;
    while let Some(word) = words.get(index) {
        let option = unquoted(word);
        if !option.starts_with('-') {
            break;
        }
        index += 1;
        if option == "--" {
            break;
        }
        let value = if option == "--returned-status" {
            index += 1;
            unquoted(words.get(index - 1)?)
        } else if let Some(value) = option.strip_prefix("--returned-status=") {
            value
        } else {
            status = Some((false, shell_number(&option[1..])?));
            continue;
        };
        let number = shell_number(value.strip_prefix('-').unwrap_or(value))?;
        status = Some((value.starts_with('-'), number));
    }
    let mut stages = smallvec::SmallVec::new();
    let mut need_command = true;
    for (position, word) in words.iter().enumerate().skip(index) {
        let value = unquoted(word);
        if *word == "\\|" || value == "|" {
            if need_command {
                return None;
            }
            need_command = true;
            continue;
        }
        if value.contains(['$', '`', '\\', '\'', '"'])
            || (*word == value && value.contains(['*', '?', '[', '{']))
        {
            return None;
        }
        if need_command {
            stages.push(position);
            need_command = false;
        }
    }
    if need_command
        || stages.len() < 2
        || status.is_some_and(|(negative, number)| number >= stages.len() + usize::from(negative))
    {
        return None;
    }
    Some(stages)
}

/// Words after a command, plus whether the end was observed rather than
/// clipped, malformed or hidden by a redirect. Most wrappers need only a prefix.
fn arguments(rest: &str, dispatch: bool) -> (smallvec::SmallVec<[&str; 4]>, bool) {
    let clipped = rest.len() > MAX_COMMAND_BYTES;
    let rest = &rest[..rest.floor_char_boundary(MAX_COMMAND_BYTES)];
    let bytes = rest.as_bytes();
    let mut words = smallvec::SmallVec::new();
    let mut at = 0;
    while dispatch || words.len() < WRAPPED_POSITIONS {
        while let Some(byte) = bytes.get(at) {
            match byte {
                b' ' | b'\t' => at += 1,
                b'\\' if bytes.get(at + 1) == Some(&b'\n') => at += 2,
                _ => break,
            }
        }
        match bytes.get(at) {
            None => return (words, !clipped),
            Some(b'#' | b'\n' | b';' | b'&' | b'|' | b')') => return (words, true),
            _ => {}
        }
        let length = word_end(&rest[at..]);
        let end = at + length;
        // A continuation inside a word joins its suffix. Never promote the
        // prefix alone to a command, option or separator.
        let joined = rest[end..].strip_prefix("\\\n").is_some_and(|tail| {
            !tail.is_empty() && !tail.starts_with([' ', '\t', '\n', ';', '|', '&', ')', '<', '>'])
        });
        if length == 0
            || joined
            || (clipped && end == bytes.len())
            || matches!(bytes.get(end), Some(b'\'' | b'"' | b'$' | b'`'))
        {
            return (words, false);
        }
        words.push(&rest[at..end]);
        at = end;
    }
    (words, false)
}

/// Length of the shell word at the start of `text`: quotes and expansions belong to it.
fn word_end(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        at = match byte {
            b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'`' => break,
            b'\\' if bytes.get(at + 1) == Some(&b'\n') => break,
            b'\\' => at + 2,
            b'\'' => match text[at + 1..].find('\'') {
                Some(length) => at + length + 2,
                None => break,
            },
            b'"' => match quoted_end(text, at) {
                Some(end) => end,
                None => break,
            },
            b'$' => match expansion_end(text, at) {
                Some(end) => end,
                None => break,
            },
            _ => at + 1,
        };
        if at > bytes.len() || !text.is_char_boundary(at) {
            at = (at..=bytes.len())
                .find(|&next| text.is_char_boundary(next))
                .unwrap_or(bytes.len());
        }
    }
    at.min(bytes.len())
}

/// Byte after the closing quote of the double-quoted string opening at `at`.
fn quoted_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut next = at + 1;
    while let Some(byte) = bytes.get(next) {
        next = match byte {
            b'"' => return Some(next + 1),
            b'\\' => next + 2,
            b'$' if matches!(bytes.get(next + 1), Some(b'(' | b'{')) => expansion_end(text, next)?,
            _ => next + 1,
        };
    }
    None
}

fn unquoted(word: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|quote| word.strip_prefix(*quote)?.strip_suffix(*quote))
        .unwrap_or(word)
}

fn function_name(word: &str) -> bool {
    let mut characters = word.bytes();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && characters
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b':' | b'.'))
}

/// Marks the functions that run their arguments as a command: `"$@"` in command position (after
/// as many own values as `shift` drops), `"$1"`, or a variable holding `$1`.
fn mark_wrappers(source: &str, facts: &mut Facts) {
    if !source.contains("$@") && !source.contains("$1") {
        return;
    }
    let lines: Vec<&str> = source.split('\n').collect();
    for symbol in &mut facts.symbols {
        if symbol.kind() != SymKind::Fn {
            continue;
        }
        let first = (symbol.line as usize).saturating_sub(1);
        let body = lines
            .get(first..(symbol.end_line as usize).min(lines.len()))
            .unwrap_or_default();
        let mut shifted = 0usize;
        let mut holder: Option<&str> = None;
        for line in body {
            if line.trim_start().starts_with('#') {
                continue;
            }
            let mut offset = 0;
            for statement in line.split_inclusive([';', '&']) {
                for (found, _) in statement.match_indices('$') {
                    let at = offset + found;
                    let Some(end) = expansion_end(line, at) else {
                        continue;
                    };
                    let expansion = &line[at..end];
                    let position = match expansion {
                        "$@" | "${@}" => shifted,
                        "$1" | "${1}" if shifted == 0 => 0,
                        _ if holder == Some(expansion[1..].trim_matches(['{', '}'])) => 0,
                        _ => continue,
                    };
                    // Single quotes hold the text of another language (`awk '{ $1 = "" }'`).
                    let literal = line[..at].matches('\'').count() % 2 == 1;
                    if position < WRAPPED_POSITIONS && !literal && opens_command(&line[..at]) {
                        symbol.flags |= bash_wrapper_flag(position);
                    }
                }
                offset += statement.len();
                let part = statement.trim_end_matches([';', '&']).trim();
                let part = part.rsplit_once("{ ").map_or(part, |(_, last)| last);
                if part == "shift" {
                    shifted += 1;
                } else if let Some(count) = part.strip_prefix("shift ") {
                    shifted += count.trim().parse::<usize>().unwrap_or(WRAPPED_POSITIONS);
                } else if let Some((name, value)) =
                    part.strip_prefix("local ").unwrap_or(part).split_once('=')
                    && shifted == 0
                    && matches!(unquoted(value), "$1" | "${1}")
                {
                    holder = Some(name);
                }
            }
        }
    }
}

/// Whether a word starting after `before` is the command of its list.
fn opens_command(before: &str) -> bool {
    let before = before.strip_suffix('"').unwrap_or(before);
    let trimmed = before.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed.ends_with([';', '&', '|', '(', '{', '!', '`']) {
        return true;
    }
    trimmed.len() < before.len()
        && trimmed
            .rsplit([' ', '\t', ';', '('])
            .next()
            .is_some_and(|word| {
                matches!(
                    word,
                    "then"
                        | "do"
                        | "else"
                        | "if"
                        | "while"
                        | "until"
                        | "elif"
                        | "time"
                        | "eval"
                        | "run"
                )
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::corpus::FileRecord;
    use crate::domain::filetype::FileType;
    use crate::domain::role::Role;
    use std::io;

    fn facts(path: &str, source: &str) -> Facts {
        let record = FileRecord {
            path: path.to_owned(),
            size: source.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Src,
            file_type: Some(FileType::Bash),
        };
        crate::extract::extract(&record, source.as_bytes())
    }

    /// The path an import of `"$DIR/../lib.sh"` names when the script assigns `DIR` as given.
    fn spec_below(assignments: &str) -> Vec<String> {
        facts(
            "bin/x.sh",
            &format!("{assignments}\nsource \"$DIR/../lib.sh\" a b\n"),
        )
        .imports
        .iter()
        .map(|import| import.spec.to_string())
        .collect()
    }

    #[test]
    fn source_paths_below_the_own_directory_are_proven() {
        for proven in [
            "DIR=\"$(dirname \"$0\")\"",
            "DIR=$(dirname -- \"${BASH_SOURCE[0]}\")",
            "DIR=\"${BASH_SOURCE[0]%/*}\"",
            "DIR=\"$(cd \"$(dirname \"$0\")\" >/dev/null 2>&1 && pwd -P)\"",
            "HERE=$(dirname $(readlink -f $0))\nDIR=\"$HERE\"",
        ] {
            assert_eq!(spec_below(proven), ["../lib.sh"], "{proven}");
        }
        let unknown = format!("{COMPUTED_SOURCE}../lib.sh");
        for unproven in [
            "",
            "DIR=/opt/tool",
            "DIR=\"$1\"",
            "DIR=\"$DIR\"",
            "DIR=$(dirname \"$0\")\nDIR=/opt/tool",
            "DIR=\"$(cd \"$(dirname \"$0\")\"; pwd)\"",
        ] {
            assert_eq!(spec_below(unproven), [unknown.as_str()], "{unproven}");
        }
    }

    #[test]
    fn only_functions_that_run_their_arguments_are_wrappers() {
        let wrapped = |body: &str| -> Vec<usize> {
            let facts = facts("x.sh", &format!("f() {{\n{body}\n}}\n"));
            (0..WRAPPED_POSITIONS)
                .filter(|&position| facts.symbols[0].flags & bash_wrapper_flag(position) != 0)
                .collect()
        };
        assert_eq!(wrapped("  \"$@\""), [0]);
        assert_eq!(wrapped("  if ! \"$@\"; then return 1; fi"), [0]);
        assert_eq!(wrapped("  out=\"$(\"$@\" 2>&1)\""), [0]);
        assert_eq!(wrapped("  n=\"$1\"; shift; \"$@\""), [1]);
        assert_eq!(wrapped("  shift 2\n  \"$@\""), [2]);
        assert_eq!(wrapped("  local name=\"$1\"\n  \"$name\" x"), [0]);
        for harmless in [
            "  echo \"$@\"",
            "  for item in \"$@\"; do echo; done",
            "  # \"$@\"",
            "  awk '{ $1=\"\"; print }' file",
            "  shift 3\n  \"$@\"",
            "  shift \"$n\"\n  \"$@\"",
        ] {
            assert_eq!(wrapped(harmless), [0usize; 0], "{harmless}");
        }
    }

    #[test]
    fn damaged_scripts_never_stop_the_extraction() -> io::Result<()> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/resolve/bash-idioms");
        for path in ["bin/main", "lib/tool.sh", "test/tool.bats"] {
            let source = std::fs::read_to_string(root.join(path))?;
            let mut damaged: Vec<String> = Vec::new();
            for at in 0..source.len() {
                damaged.push(source[..at].to_owned());
                for replacement in ["\"", "'", "`", "$", "${", "$(", "\\", "\u{e9}", "\n"] {
                    damaged.push(format!(
                        "{}{replacement}{}",
                        &source[..at],
                        &source[at + 1..]
                    ));
                }
            }
            for text in &damaged {
                for reference in &facts(path, text).refs {
                    let argument = reference
                        .qualifier
                        .as_deref()
                        .is_some_and(|qualifier| qualifier.starts_with(BASH_ARGUMENT));
                    if argument {
                        assert!(
                            text[reference.byte as usize..]
                                .trim_start_matches(['"', '\''])
                                .starts_with(reference.name.as_str()),
                            "{text}"
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
