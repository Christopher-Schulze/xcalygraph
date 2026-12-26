//! Bash facts that need the text around a proven command: `source` paths behind variables, Bats
//! `load`, and functions called through a command wrapper (`run f`, `try f`). One text pass for
//! the fast skim and the grammar path, so both give the same facts.

use std::borrow::Cow;

use crate::domain::facts::{
    BASH_ARGUMENT, BASH_WRAPPED_POSITIONS as WRAPPED_POSITIONS, BashSite, COMPUTED_SOURCE, Facts,
    Import, NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind, SymKind, bash_wrapper_flag,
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
pub fn complete(
    source: &str,
    facts: &mut Facts,
    builtin: fn(&str) -> bool,
    spans: &[(usize, usize)],
    root: Option<tree_sitter::Node<'_>>,
) -> Option<()> {
    mark_wrappers(source, facts);
    let mut found: Vec<Ref> = Vec::new();
    let mut loads = Vec::new();
    let mut quoted_load = false;
    let local = |name: &str| facts.symbols.iter().any(|s| *s.name == *name);
    facts.refs.retain_mut(|reference| {
        if reference.kind != RefKind::Call
            || reference.byte == NO_BYTE
            || reference.qualifier.is_some()
        {
            return true;
        }
        let Some(rest) = source
            .get(reference.byte as usize..)
            .and_then(|text| text.strip_prefix(reference.name.as_str()))
        else {
            return true;
        };
        let command = if reference.name == "\\." {
            Some(Cow::Borrowed("."))
        } else {
            literal_command(reference.name.as_str())
        };
        let Some(command) = command else {
            return false;
        };
        if let Cow::Owned(decoded) = command {
            quoted_load |= matches!(decoded.as_str(), "source" | "." | "load");
            if builtin(&decoded)
                && !facts.symbols.iter().any(|symbol| {
                    *symbol.name == *decoded
                        && (reference.scope.is_some() || symbol.line <= reference.line)
                })
            {
                return false;
            }
            reference.name = decoded.into();
        }
        let name = reference.name.as_str();
        let (words, complete) = arguments(rest, name);
        if name == "eval" && complete {
            eval_calls(source, reference, &words, &mut found);
        }
        if matches!(name, "source" | "." | "\\." | "load") && !local(name) {
            if let Some(word) = words.first()
                && let Some(import) = load_import(
                    &source[..reference.byte as usize],
                    word,
                    reference.line,
                    name == "load",
                )
            {
                loads.push((
                    import,
                    shell_site(root, reference.byte, reference.scope, false),
                ));
            }
            return name == "load";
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
        true
    });
    if quoted_load && root.is_none() {
        return None;
    }
    record_sites(source, facts, spans, root, loads)?;
    facts.refs.extend(found);
    Some(())
}

/// Decode only a complete command word. Quote removal never turns a dynamic
/// suffix into evidence for the preceding literal prefix.
fn literal_command(raw: &str) -> Option<Cow<'_, str>> {
    if !raw.contains(['\\', '"', '\'', '$', '`']) {
        return Some(Cow::Borrowed(raw));
    }
    if raw.len() > MAX_COMMAND_BYTES || raw.contains(['$', '`']) {
        return None;
    }
    let mut value = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' if quote.is_none() => quote = Some(c),
            _ if quote == Some(c) => quote = None,
            '\\' if quote.is_none() => {
                let escaped = chars.next()?;
                if escaped != '\n' {
                    value.push(escaped);
                }
            }
            _ => value.push(c),
        }
    }
    (quote.is_none() && function_name(&value)).then_some(Cow::Owned(value))
}

/// Bash joins eval arguments with spaces. Keep a slice per untransformed
/// fragment so even a multi-line command maps to the original physical byte.
fn eval_calls(source: &str, reference: &Ref, words: &[&str], found: &mut Vec<Ref>) {
    let words = words.strip_prefix(&["--"]).unwrap_or(words);
    let mut fragments = smallvec::SmallVec::<[&str; 4]>::new();
    for &word in words {
        let value = unquoted(word);
        let literal = if word.starts_with('\'') {
            value != word && !value.contains('\'')
        } else if word.starts_with('"') {
            value != word && !value.contains(['"', '$', '`', '\\'])
        } else {
            function_name(word) || word.bytes().all(|b| b.is_ascii_digit())
        };
        if !literal {
            return;
        }
        fragments.push(value);
    }
    let program = match fragments.as_slice() {
        [] => return,
        [only] => Cow::Borrowed(*only),
        many => Cow::Owned(many.join(" ")),
    };
    let mut parts = fragments.iter();
    let mut base = 0;
    let mut part = parts.next().copied().unwrap_or_default();
    let mut previous = reference.byte as usize;
    let mut line = reference.line;
    command_names(&program, |node| {
        let Some(name) = literal_command(&program[node.byte_range()]) else {
            return;
        };
        if !function_name(&name) {
            return;
        }
        while node.start_byte() >= base + part.len() {
            base += part.len() + 1;
            let Some(next) = parts.next() else {
                return;
            };
            part = next;
        }
        let byte = part.as_ptr() as usize - source.as_ptr() as usize + node.start_byte() - base;
        line += memchr::memchr_iter(b'\n', &source.as_bytes()[previous..byte]).count() as u32;
        previous = byte;
        found.push(Ref {
            name: name.as_ref().into(),
            qualifier: Some(format!("{BASH_ARGUMENT}eval program").into()),
            line,
            byte: u32::try_from(byte).unwrap_or(NO_BYTE),
            arity: crate::domain::facts::NO_ARITY,
            ..*reference
        });
    });
}

/// In a parameter pattern the grammar can hide a substitution in a single
/// regex leaf. Only open a balanced, unescaped substitution in plain text.
pub(super) fn pattern_calls(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    spans: &[(usize, usize)],
    facts: &mut Facts,
) {
    let Ok(pattern) = node.utf8_text(source) else {
        return;
    };
    if pattern.len() > MAX_COMMAND_BYTES
        || !node
            .parent()
            .is_some_and(|parent| parent.kind() == "expansion")
    {
        return;
    }
    let Some(start) = pattern.find("$(") else {
        return;
    };
    if pattern[..start].contains(['\\', '\'', '"', '$', '`', '\n'])
        || pattern[start..].starts_with("$((")
    {
        return;
    }
    let Some(end) = expansion_end(pattern, start) else {
        return;
    };
    let program = &pattern[start..end];
    let base = node.start_byte() + start;
    let scope = spans
        .iter()
        .enumerate()
        .rev()
        .find(|(_, (from, to))| *from <= base && base < *to)
        .map(|(index, _)| index as u32);
    command_names(program, |command| {
        if command.start_byte() == 0 {
            return;
        }
        facts.refs.push(Ref {
            kind: RefKind::Call,
            name: program[command.byte_range()].into(),
            qualifier: None,
            scope,
            line: (node.start_position().row + command.start_position().row + 1) as u32,
            byte: u32::try_from(base + command.start_byte()).unwrap_or(NO_BYTE),
            arity: crate::domain::facts::NO_ARITY,
        });
    });
}

/// Visit real commands in source order without interpreting shell text or
/// descending into definitions. Both callers supply bounded input.
fn command_names(program: &str, mut visit: impl FnMut(tree_sitter::Node<'_>)) {
    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .is_err()
    {
        return;
    }
    let Some(tree) = parser.parse(program.as_bytes(), None) else {
        return;
    };
    let root = tree.root_node();
    if root.has_error() {
        return;
    }
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "function_definition" {
            continue;
        }
        for index in (0..node.child_count()).rev() {
            if let Some(child) = node.child(index) {
                pending.push(child);
            }
        }
        if node.kind() == "command_name" {
            visit(node);
        }
    }
}

/// The grammar supplies the boundaries of conditional and isolated commands.
/// The skim declines such declarations before arriving here.
fn shell_site(
    root: Option<tree_sitter::Node<'_>>,
    byte: u32,
    owner: Option<u32>,
    definition: bool,
) -> BashSite {
    let mut site = BashSite {
        byte,
        owner,
        ..BashSite::default()
    };
    let start = byte as usize;
    let mut cursor = root.and_then(|node| node.named_descendant_for_byte_range(start, start + 1));
    while let Some(node) = cursor {
        match node.kind() {
            "function_definition" if !definition || node.start_byte() != start => break,
            "subshell" | "command_substitution" | "process_substitution" => {
                site.end = Some(node.end_byte() as u32);
                break;
            }
            "if_statement"
            | "case_item"
            | "while_statement"
            | "for_statement"
            | "c_style_for_statement" => site.conditional = true,
            "list" if node.start_byte() < start => site.conditional = true,
            _ if node.next_sibling().is_some_and(|s| s.kind() == "&")
                || node
                    .parent()
                    .is_some_and(|parent| parent.kind() == "pipeline") =>
            {
                site.end = Some(node.end_byte() as u32);
                break;
            }
            _ => {}
        }
        cursor = node.parent();
    }
    site
}

fn record_sites(
    source: &str,
    facts: &mut Facts,
    spans: &[(usize, usize)],
    root: Option<tree_sitter::Node<'_>>,
    mut loads: Vec<(Import, BashSite)>,
) -> Option<()> {
    let mut identities = Vec::new();
    loads.sort_by_key(|(_, site)| site.byte);
    // Only an unambiguous file-level function can install helpers on return.
    // Index invocations once, even if an initializer loads many files.
    let mut activations = crate::domain::hash::FastMap::default();
    if loads.iter().any(|(_, site)| site.owner.is_some()) {
        for (index, symbol) in facts.symbols.iter().enumerate() {
            if symbol.parent.is_none() && symbol.kind() == SymKind::Fn {
                activations
                    .entry(symbol.name)
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some((index, None)));
            }
        }
        for call in &facts.refs {
            if call.scope.is_none()
                && call.qualifier.is_none()
                && call.kind == RefKind::Call
                && call.byte != NO_BYTE
                && let Some(Some((index, activation))) = activations.get_mut(&call.name)
                && spans
                    .get(*index)
                    .is_some_and(|&(_, end)| end <= call.byte as usize)
                && activation.is_none_or(|(_, byte)| call.byte < byte)
            {
                let outer = shell_site(root, call.byte, None, false);
                if outer.end.is_none() && !outer.conditional {
                    *activation = Some((call.line, call.byte));
                }
            }
        }
    }
    for (import, mut site) in loads {
        if site.end.is_none()
            && let Some(owner) = site.owner
            && let Some(Some((index, activation))) =
                activations.get(&facts.symbols[owner as usize].name)
            && *index == owner as usize
        {
            // The skim knows function ownership but a call in a subshell
            // cannot install definitions in the parent shell.
            if activation.is_some() && root.is_none() {
                return None;
            }
            site.activation = *activation;
        }
        identities.push(SourceIdentity {
            kind: SourceIdentityKind::BashImportSite,
            index: facts.imports.len() as u32,
            identity: site.encode(),
        });
        facts.imports.push(import);
    }
    for (index, &(start, _)) in spans.iter().enumerate() {
        let Some(symbol) = facts.symbols.get(index) else {
            continue;
        };
        if symbol.kind() != SymKind::Fn {
            continue;
        }
        let site = shell_site(root, start as u32, symbol.parent, true);
        // Line order is sufficient for ordinary definitions starting a line.
        if site.conditional
            || site.end.is_some()
            || source.as_bytes()[..start]
                .iter()
                .rev()
                .take_while(|&&b| b != b'\n')
                .any(|&b| !matches!(b, b' ' | b'\t'))
        {
            identities.push(SourceIdentity {
                kind: SourceIdentityKind::BashDefinitionSite,
                index: index as u32,
                identity: site.encode(),
            });
        }
    }
    if !identities.is_empty() {
        facts.source_identities = Some(identities.into_boxed_slice());
    }
    Some(())
}

/// Bats load adds an extension. Shell source and dot preserve the path.
fn load_import(source: &str, word: &str, line: u32, bats: bool) -> Option<Import> {
    let path = if word.contains(['$', '`']) && !word.starts_with('\'') {
        source_path(source, word)?
    } else {
        unquoted(word).to_owned()
    };
    let named = path.rsplit('/').next().is_some_and(|name| !name.is_empty());
    named.then(|| Import {
        spec: if !bats || path.ends_with(".bash") || path.ends_with(".sh") {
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
    if matches!(base, "$BATS_TEST_DIRNAME" | "${BATS_TEST_DIRNAME}")
        && !source.contains("BATS_TEST_DIRNAME=")
    {
        return Some(format!("$BATS_TEST_DIRNAME/{tail}"));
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
fn arguments<'a>(rest: &'a str, command: &str) -> (smallvec::SmallVec<[&'a str; 4]>, bool) {
    let dispatch = matches!(command, "run" | "bats_pipe" | "eval");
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
        // A redirect belongs to the outer eval invocation, never its program.
        // Consume one target, then resume validation of every remaining argument.
        if command == "eval" {
            let tail = rest[at..].trim_start_matches(|c: char| c.is_ascii_digit());
            if let Some(after) = [">>", ">&", "<&", "<<", ">", "<"]
                .iter()
                .find_map(|op| tail.strip_prefix(op))
            {
                let target = after.trim_start_matches([' ', '\t']);
                let size = word_end(target);
                if size == 0 || target.starts_with('#') || (clipped && size == target.len()) {
                    return (words, false);
                }
                at = rest.len() - target.len() + size;
                continue;
            }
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
    if !source.contains("$@")
        && !source.contains("$1")
        && !source.contains("${@}")
        && !source.contains("${1}")
    {
        return;
    }
    // Require a parser-proven dynamic command in the same function. The
    // spelling alone also occurs in comments, arguments and here documents.
    let mut commands = crate::domain::hash::FastMap::default();
    for reference in &facts.refs {
        let Some(scope) = reference.scope else {
            continue;
        };
        let raw = reference.name.as_str();
        let value = raw
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(raw);
        if reference.kind == RefKind::Call && value.starts_with('$') && reference.byte != NO_BYTE {
            commands.insert((scope, reference.byte as usize), value);
        }
    }
    if commands.is_empty() {
        return;
    }
    let lines: Vec<&str> = source.split('\n').collect();
    for (scope, symbol) in facts.symbols.iter_mut().enumerate() {
        if symbol.kind() != SymKind::Fn {
            continue;
        }
        let first = (symbol.line as usize).saturating_sub(1);
        let body = lines
            .get(first..(symbol.end_line as usize).min(lines.len()))
            .unwrap_or_default();
        let mut shifted = 0usize;
        let mut holder = None;
        for line in body {
            if line.trim_start().starts_with('#') {
                continue;
            }
            for statement in line.split_inclusive([';', '&']) {
                let start = statement.as_ptr() as usize - source.as_ptr() as usize;
                for (offset, _) in statement.match_indices(['$', '"']) {
                    let Some(&expansion) = commands.get(&(scope as u32, start + offset)) else {
                        continue;
                    };
                    let position = match expansion {
                        "$@" | "${@}" | "$1" | "${1}" => shifted,
                        _ if holder == Some(expansion[1..].trim_matches(['{', '}'])) => 0,
                        _ => continue,
                    };
                    if position < WRAPPED_POSITIONS {
                        symbol.flags |= bash_wrapper_flag(position);
                    }
                }
                let part = statement.trim_end_matches([';', '&']).trim();
                let part = part.rsplit_once("{ ").map_or(part, |(_, last)| last);
                if part == "shift" {
                    shifted = shifted.saturating_add(1);
                } else if let Some(count) = part.strip_prefix("shift ") {
                    shifted = shifted
                        .saturating_add(count.trim().parse::<usize>().unwrap_or(WRAPPED_POSITIONS));
                } else if let Some((name, value)) =
                    part.strip_prefix("local ").unwrap_or(part).split_once('=')
                {
                    if shifted == 0
                        && !value.starts_with('\'')
                        && matches!(unquoted(value), "$1" | "${1}")
                    {
                        holder = Some(name);
                    } else if holder == Some(name) {
                        holder = None;
                    }
                }
            }
        }
    }
    // A Bats adapter can put an argument-running helper at the end of
    // its options array. Only a proven local wrapper can forward that call.
    for reference in &facts.refs {
        if reference.name != "run" || reference.byte == NO_BYTE {
            continue;
        }
        let Some(scope) = reference.scope.map(|i| i as usize) else {
            continue;
        };
        let Some(rest) = source
            .get(reference.byte as usize..)
            .and_then(|s| s.strip_prefix("run"))
        else {
            continue;
        };
        let (words, complete) = arguments(rest, "run");
        let [prefix, args] = words.as_slice() else {
            continue;
        };
        if !complete || *args != r#""$@""# {
            continue;
        }
        let Some(array) = prefix
            .strip_prefix(r#""${"#)
            .and_then(|s| s.strip_suffix(r#"[@]}""#))
        else {
            continue;
        };
        let start = facts.symbols[scope].line.saturating_sub(1) as usize;
        let end = reference.line.saturating_sub(1) as usize;
        let Some(body) = lines.get(start..end) else {
            continue;
        };
        let mut writes = body.iter().rev().filter_map(|line| {
            let code = line.trim();
            let suffix = code
                .strip_prefix("local -a ")
                .unwrap_or(code)
                .strip_prefix(array)?;
            suffix.starts_with(['+', '=', '[']).then_some(suffix)
        });
        let Some(helper) = writes
            .next()
            .and_then(|w| w.strip_prefix("+=(")?.strip_suffix(')'))
        else {
            continue;
        };
        // An existing command in the array would receive the helper as data.
        let mut options = writes.skip_while(|w| *w == r#"+=("$1")"#);
        if options.next() == Some("=()")
            && facts
                .symbols
                .iter()
                .any(|s| s.name == helper && s.flags & bash_wrapper_flag(0) != 0)
        {
            facts.symbols[scope].flags |= crate::domain::facts::FLAG_BASH_RUN_FORWARD;
        }
    }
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
            let check = |text: &str| {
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
            };
            let mut damaged = String::with_capacity(source.len() + 1);
            for (at, ch) in source.char_indices() {
                check(&source[..at]);
                damaged.clear();
                damaged.push_str(&source[..at]);
                for replacement in ["\"", "'", "`", "$", "${", "$(", "\\", "\u{e9}", "\n"] {
                    damaged.truncate(at);
                    damaged.push_str(replacement);
                    damaged.push_str(&source[at + ch.len_utf8()..]);
                    check(&damaged);
                }
            }
        }
        Ok(())
    }
}
