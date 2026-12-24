//! Robot Framework, read row by row the way its own parser does: cells split by two blanks, a tab
//! or pipes, `...` continues a row, sections decide what a row means.

use crate::domain::facts::{
    self, EnvAccess, EnvRead, FLAG_ENTRY, FLAG_TEST, Facts, Import, NO_ARITY, Ref, RefKind,
    SymKind, Symbol,
};
use crate::domain::hash::FastSet as HashSet;
use crate::extract::robot_words::{HEADERS, SETTINGS};

/// Marks an import as a Python library or as a file of variables; a resource has none.
pub const LIBRARY: &str = "Library";
pub const VARIABLES: &str = "Variables";

#[derive(Clone, Copy)]
struct Cell<'t> {
    text: &'t str,
    line: u32,
    byte: u32,
}

type Row<'t> = Vec<Cell<'t>>;

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Settings,
    Variables,
    Tests,
    Tasks,
    Keywords,
    Other,
}

/// Case, blanks and underscores do not matter in names (`Open Store`, `open_store`).
pub fn key(name: &str) -> String {
    name.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

/// A word in the language of the file or in English.
fn english(word: String, words: &[(&str, &'static str)]) -> String {
    match words.binary_search_by(|(name, _)| (*name).cmp(word.as_str())) {
        Ok(at) => words[at].1.to_owned(),
        Err(_) => word,
    }
}

/// Cells of one line; the first is empty in an indented one.
fn cells(line: &str, number: u32, start: usize) -> Row<'_> {
    let mut row = Vec::new();
    let mut push = |from: usize, to: usize| {
        let text = &line[from..to];
        let trimmed = text.trim();
        let lead = text.len() - text.trim_start().len();
        row.push(Cell {
            text: trimmed,
            line: number,
            byte: (start + from + lead) as u32,
        });
    };
    let trimmed = line.trim_start();
    let piped = trimmed == "|" || trimmed.starts_with("| ") || trimmed.starts_with("|\t");
    if piped {
        let first = line.len() - trimmed.len() + 1;
        let mut from = first;
        let mut before = ' ';
        for (at, ch) in line.char_indices().skip_while(|(at, _)| *at < first) {
            let blank = line[at + ch.len_utf8()..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
            if ch == '|' && before.is_whitespace() && blank {
                push(from, at);
                from = at + 1;
            }
            before = ch;
        }
        if !line[from..].trim().is_empty() {
            push(from, line.len());
        }
    } else {
        let (mut from, mut gap) = (0, None::<(usize, bool)>);
        for (at, ch) in line.char_indices() {
            if ch.is_whitespace() {
                // Two blanks or one tab separate.
                gap = Some(gap.map_or((at, ch == '\t'), |(start, _)| (start, true)));
            } else if let Some((start, separates)) = gap.take()
                && (separates || start == 0)
            {
                push(from, start);
                from = at;
            }
        }
        push(from, line.len());
    }
    if let Some(comment) = row.iter().position(|cell| cell.text.starts_with('#')) {
        row.truncate(comment);
    }
    while row.last().is_some_and(|cell| cell.text.is_empty()) {
        row.pop();
    }
    row
}

/// The rows of a file with their section; continued rows are joined.
fn rows(text: &str) -> Vec<(Section, Row<'_>)> {
    let mut rows: Vec<(Section, Row)> = Vec::new();
    let mut section = Section::Other;
    let mut start = 0;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (number, line) in text.split('\n').enumerate() {
        let mut row = cells(line.trim_end_matches('\r'), number as u32 + 1, start);
        start += line.len() + 1;
        let Some(first) = row.iter().position(|cell| !cell.text.is_empty()) else {
            continue;
        };
        if row[first].text == "..." {
            if let Some((_, last)) = rows.last_mut() {
                last.extend(row.drain(first + 1..));
            }
            continue;
        }
        if first == 0 && row[0].text.starts_with('*') {
            let name = english(key(row[0].text.trim_matches(['*', ' '])), HEADERS);
            section = match name.trim_end_matches('s') {
                "setting" => Section::Settings,
                "variable" => Section::Variables,
                "testcase" => Section::Tests,
                "task" => Section::Tasks,
                "keyword" => Section::Keywords,
                _ => Section::Other,
            };
            // A row behind the header starts anew.
            rows.push((Section::Other, Vec::new()));
            continue;
        }
        rows.push((section, row));
    }
    rows.retain(|(section, row)| *section != Section::Other && !row.is_empty());
    rows
}

/// The name inside `${row}`, `@{rows} =` and `${row}[id] =`: a cell that takes a value.
fn assigned(text: &str) -> Option<&str> {
    let (text, sets) = match text.strip_suffix('=') {
        Some(text) => (text.trim_end(), true),
        None => (text, false),
    };
    let inside = text.strip_prefix(['$', '@', '&'])?.strip_prefix('{')?;
    let end = inside.find('}')?;
    let behind = &inside[end + 1..];
    let whole = behind.is_empty() || sets && behind.starts_with('[') && behind.ends_with(']');
    (whole && !inside[..end].contains('{')).then_some(&inside[..end])
}

/// `port` of `${port: int}`: the key of a name that a keyword sets itself.
fn local(name: &str) -> String {
    key(name.split(':').next().unwrap_or(name))
}

/// Words that steer a test instead of calling a keyword.
fn steers(word: &str) -> bool {
    matches!(word, "BREAK" | "CONTINUE" | "RETURN")
}

/// Where a keyword of the standard library takes the name of the keyword to run.
fn runner(name: &str) -> Option<usize> {
    Some(match name {
        "runkeyword"
        | "runkeywordandcontinueonfailure"
        | "runkeywordandignoreerror"
        | "runkeywordandreturn"
        | "runkeywordandreturnstatus"
        | "runkeywordandwarnonfailure"
        | "runkeywordiftestfailed"
        | "runkeywordiftestpassed"
        | "runkeywordiftimeoutoccurred"
        | "runkeywordifalltestspassed"
        | "runkeywordifanytestsfailed" => 0,
        "runkeywordandexpecterror"
        | "runkeywordandreturnif"
        | "runkeywordunless"
        | "repeatkeyword" => 1,
        "waituntilkeywordsucceeds" => 2,
        _ => return None,
    })
}

struct Reader<'f> {
    facts: &'f mut Facts,
    scope: Option<u32>,
    /// Variables that the test or keyword sets itself.
    own: HashSet<String>,
    read: HashSet<String>,
}

pub fn extract(text: &str, facts: &mut Facts) {
    let rows = rows(text);
    let template = rows.iter().any(|(section, row)| {
        *section == Section::Settings
            && matches!(
                english(key(row[0].text), SETTINGS).as_str(),
                "testtemplate" | "tasktemplate"
            )
            && row.get(1).is_some_and(|name| !none(name.text))
    });
    let mut reader = Reader {
        facts,
        scope: None,
        own: HashSet::default(),
        read: HashSet::default(),
    };
    let mut at = 0;
    while at < rows.len() {
        let (section, row) = &rows[at];
        match section {
            Section::Settings => reader.setting(row),
            Section::Variables => reader.variable(row),
            _ => {
                let end = rows[at + 1..]
                    .iter()
                    .position(|(other, row)| other != section || !row[0].text.is_empty())
                    .map_or(rows.len(), |next| at + 1 + next);
                reader.definition(*section, &rows[at..end], template);
                at = end;
                continue;
            }
        }
        at += 1;
    }
}

fn none(text: &str) -> bool {
    text.is_empty() || text.eq_ignore_ascii_case("none")
}

impl Reader<'_> {
    fn setting(&mut self, row: &[Cell]) {
        let Some(value) = row.get(1).filter(|cell| !cell.text.is_empty()) else {
            return;
        };
        let name = english(key(row[0].text), SETTINGS);
        match name.as_str() {
            "resource" | "library" | "variables" => {
                let alias = row
                    .iter()
                    .position(|cell| matches!(cell.text, "AS" | "WITH NAME"))
                    .and_then(|at| row.get(at + 1));
                self.facts.imports.push(Import {
                    spec: value.text.into(),
                    alias: alias.map(|alias| alias.text.into()),
                    names: match name.as_str() {
                        "library" => vec![LIBRARY.into()],
                        "variables" => vec![VARIABLES.into()],
                        _ => Vec::new(),
                    },
                    line: row[0].line,
                    reexport: false,
                    type_only: false,
                });
            }
            "suitesetup" | "suiteteardown" | "testsetup" | "testteardown" | "testtemplate"
            | "tasksetup" | "taskteardown" | "tasktemplate" => {
                self.scope = None;
                self.own.clear();
                self.read.clear();
                self.call(&row[1..]);
            }
            _ => {}
        }
    }

    fn variable(&mut self, row: &[Cell]) {
        let Some(name) = assigned(row[0].text) else {
            return;
        };
        // `${PORT: int}` states a type.
        let name = name.split(": ").next().unwrap_or(name);
        self.symbol(SymKind::Var, name, row, row);
        self.scope = None;
        self.own.clear();
        self.read.clear();
        self.variables(&row[1..]);
    }

    fn symbol(&mut self, kind: SymKind, name: &str, row: &[Cell], signature: &[Cell]) {
        let signature: Vec<&str> = signature.iter().map(|cell| cell.text).collect();
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            line: row[0].line,
            end_line: row.last().map_or(row[0].line, |cell| cell.line),
            signature: facts::clip(&signature.join("  "), 160).into(),
            exported: true,
            ..Symbol::default()
        });
    }

    fn definition(&mut self, section: Section, rows: &[(Section, Row)], template: bool) {
        let head = &rows[0].1;
        if head[0].text.is_empty() {
            return;
        }
        let steps: Vec<&[Cell]> = rows
            .iter()
            .map(|(_, row)| {
                let mut row = &row[1..];
                // `\    Log` inside a `:FOR` of older versions
                while row
                    .first()
                    .is_some_and(|cell| matches!(cell.text, "" | "\\"))
                {
                    row = &row[1..];
                }
                row
            })
            .filter(|row| !row.is_empty())
            .collect();
        let setting = |name: &str| {
            steps
                .iter()
                .find(|row| english(key(row[0].text), SETTINGS) == name)
                .map(|row| &row[1..])
        };
        let mut signature = vec![head[0]];
        signature.extend(setting("[arguments]").unwrap_or_default());
        self.symbol(SymKind::Fn, head[0].text, &head[..1], &signature);
        let symbol = self.facts.symbols.len() - 1;
        let last = rows
            .iter()
            .flat_map(|(_, row)| row.last())
            .map(|cell| cell.line)
            .max();
        let documentation: Vec<&str> = setting("[documentation]")
            .unwrap_or_default()
            .iter()
            .map(|cell| cell.text)
            .collect();
        let stored = &mut self.facts.symbols[symbol];
        stored.end_line = last.unwrap_or(stored.line);
        stored.flags = match section {
            Section::Tests => FLAG_TEST,
            Section::Tasks => FLAG_ENTRY,
            _ => 0,
        };
        if let Some(sentence) = documentation.join(" ").split(". ").next() {
            stored.doc = facts::clip(sentence.trim_end_matches('.'), 120).into();
        }
        self.scope = Some(symbol as u32);
        self.own.clear();
        self.read.clear();
        let templated = section != Section::Keywords
            && match setting("[template]") {
                Some(name) => name.first().is_some_and(|name| !none(name.text)),
                None => template,
            };
        // `Open ${browser} Browser` takes an argument in its name.
        for (at, _) in head[0].text.match_indices("${") {
            let inside = &head[0].text[at + 2..];
            self.own
                .extend(inside.find('}').map(|end| local(&inside[..end])));
        }
        for row in &steps {
            let first = row[0].text;
            if english(key(first), SETTINGS) == "[arguments]" {
                for argument in &row[1..] {
                    let name = argument
                        .text
                        .split_inclusive('}')
                        .next()
                        .unwrap_or_default();
                    self.own.extend(assigned(name).map(local));
                }
                continue;
            }
            let loops = matches!(first, "FOR" | ":FOR" | ": FOR");
            // The rows of a template are data.
            if loops || !templated {
                for cell in row.iter().skip(usize::from(loops)) {
                    match assigned(cell.text) {
                        Some(name) => drop(self.own.insert(local(name))),
                        None => break,
                    }
                }
            }
            let sets = match first {
                "VAR" => row.get(1),
                "EXCEPT" => row.last(),
                _ => None,
            };
            self.own
                .extend(sets.and_then(|cell| assigned(cell.text)).map(local));
        }
        for row in &steps {
            self.step(row, templated);
        }
    }

    fn step(&mut self, row: &[Cell], templated: bool) {
        let first = row[0].text;
        if first.starts_with('[') && first.ends_with(']') {
            match english(key(first), SETTINGS).as_str() {
                "[setup]" | "[teardown]" | "[template]" => self.call(&row[1..]),
                "[arguments]" | "[return]" | "[timeout]" | "[tags]" => self.variables(&row[1..]),
                _ => {}
            }
            return;
        }
        match first {
            "FOR" | ":FOR" | ": FOR" | "WHILE" | "EXCEPT" | "RETURN" | "VAR" | "GROUP" => {
                self.variables(&row[1..]);
                return;
            }
            "END" | "TRY" | "FINALLY" | "BREAK" | "CONTINUE" => return,
            "IF" | "ELSE IF" | "ELSE" => {
                self.branches(row);
                return;
            }
            _ => {}
        }
        // `${row}=    Find Row    1`
        let value = row
            .iter()
            .position(|cell| assigned(cell.text).is_none())
            .unwrap_or(row.len());
        let rest = &row[value..];
        if templated {
            self.variables(row);
        } else if rest.first().is_some_and(|cell| cell.text == "IF") {
            self.branches(rest);
        } else {
            self.call(rest);
        }
    }

    /// `IF    ${a}    Kw One    x    ELSE IF    ${b}    Kw Two    ELSE    Kw Three`
    fn branches(&mut self, row: &[Cell]) {
        let mut from = 0;
        while from < row.len() {
            let to = row[from + 1..]
                .iter()
                .position(|cell| matches!(cell.text, "ELSE IF" | "ELSE"))
                .map_or(row.len(), |next| from + 1 + next);
            let body = from + if row[from].text == "ELSE" { 1 } else { 2 };
            self.variables(&row[from + 1..body.min(to)]);
            if body < to && steers(row[body].text) {
                self.variables(&row[body + 1..to]);
            } else if body < to {
                self.call(&row[body..to]);
            }
            from = to;
        }
    }

    /// A keyword with its arguments, some of which can be keywords again.
    fn call(&mut self, row: &[Cell]) {
        self.variables(row);
        let mut open = vec![row];
        while let Some(row) = open.pop() {
            // `Run Keyword    ${keyword}` is chosen at run time.
            let Some(name) = row
                .first()
                .filter(|name| !none(name.text) && !is_variable(name.text))
            else {
                continue;
            };
            self.facts.refs.push(Ref {
                kind: RefKind::Call,
                name: name.text.into(),
                qualifier: None,
                scope: self.scope,
                line: name.line,
                byte: name.byte,
                arity: NO_ARITY,
            });
            let arguments = &row[1..];
            let own = key(name.text);
            let first = open.len();
            match own.strip_prefix("builtin.").unwrap_or(&own) {
                "runkeywords" => {
                    if arguments.iter().any(|cell| cell.text == "AND") {
                        open.extend(arguments.split(|cell| cell.text == "AND"));
                    } else {
                        open.extend(arguments.chunks(1));
                    }
                }
                "runkeywordif" => conditions(arguments, &mut open),
                name => open.extend(runner(name).and_then(|at| arguments.get(at..))),
            }
            open[first..].reverse();
        }
    }

    /// `${HOST}` and `%{HOME}` inside cells.
    fn variables(&mut self, row: &[Cell]) {
        for cell in row {
            for (at, _) in cell.text.match_indices('{') {
                let Some(mark) = cell.text[..at].chars().next_back() else {
                    continue;
                };
                if !matches!(mark, '$' | '@' | '&' | '%') {
                    continue;
                }
                // `\${row}` is a text, `\\${row}` a backslash and a variable.
                let before = &cell.text[..at - 1];
                if (before.len() - before.trim_end_matches('\\').len()) % 2 == 1 {
                    continue;
                }
                let inside = &cell.text[at + 1..];
                let Some(end) = inside.find('}') else {
                    continue;
                };
                // `${row${id}}` is put together at run time.
                let name = inside[..end].trim();
                if name.contains('{')
                    || !name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
                {
                    continue;
                }
                if mark == '%' {
                    self.facts.envs.push(EnvRead {
                        name: name.to_owned(),
                        scope: self.scope,
                        line: cell.line,
                        access: EnvAccess::Read,
                    });
                    continue;
                }
                let whole = key(name);
                let start = key(variable_start(name));
                if BUILT_IN.contains(&start.as_str())
                    || self.own.contains(&whole)
                    || self.own.contains(&start)
                    || !self.read.insert(whole)
                {
                    continue;
                }
                self.facts.refs.push(Ref {
                    kind: RefKind::Value,
                    name: name.into(),
                    qualifier: None,
                    scope: self.scope,
                    line: cell.line,
                    byte: cell.byte + at as u32 + 1,
                    arity: NO_ARITY,
                });
            }
        }
    }
}

/// `row` of `${row.id}` and `${row + 1}`; the whole name counts first.
pub fn variable_start(name: &str) -> &str {
    let end = name
        .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | ' ')))
        .unwrap_or(name.len());
    name[..end].trim_end()
}

/// `${keyword}` or `${row}[keyword]` and nothing else.
fn is_variable(text: &str) -> bool {
    text.starts_with(['$', '@', '&'])
        && text[1..].starts_with('{')
        && text
            .find('}')
            .is_some_and(|end| matches!(text.as_bytes().get(end + 1), None | Some(b'[')))
}

/// The keywords behind the conditions of `Run Keyword If    ${a}    Kw One    x    ELSE    Kw Two`.
fn conditions<'r, 't>(arguments: &'r [Cell<'t>], open: &mut Vec<&'r [Cell<'t>]>) {
    let (mut from, mut skip) = (0, 1);
    while from < arguments.len() {
        let to = arguments[from..]
            .iter()
            .skip(1)
            .position(|cell| matches!(cell.text, "ELSE IF" | "ELSE"))
            .map_or(arguments.len(), |next| from + 1 + next);
        open.extend(arguments.get(from + skip..to));
        skip = if arguments.get(to).is_some_and(|cell| cell.text == "ELSE") {
            1
        } else {
            2
        };
        from = to;
    }
}

const BUILT_IN: [&str; 22] = [
    "curdir",
    "execdir",
    "tempdir",
    "space",
    "empty",
    "true",
    "false",
    "none",
    "null",
    "testname",
    "testtags",
    "testdocumentation",
    "teststatus",
    "testmessage",
    "prevtestname",
    "prevteststatus",
    "prevtestmessage",
    "suitename",
    "suitesource",
    "suitestatus",
    "outputdir",
    "loglevel",
];

/// Decorators of a Python file that make or hide keywords, as lines `line, mark, value` of the
/// definition below them, and `0, all, names` for `__all__`.
pub fn library_marks(text: &str) -> Option<String> {
    memchr::memmem::find(text.as_bytes(), b"robot")?;
    let mut marks = Vec::new();
    let mut open: Vec<(&str, String)> = Vec::new();
    let (mut start, mut behind) = (0, 0);
    for (number, line) in text.split_inclusive('\n').enumerate() {
        let from = start + line.len() - line.trim_start().len();
        start += line.len();
        let line = line.trim();
        if from < behind {
            continue;
        }
        if let Some(decorator) = line.strip_prefix('@') {
            let name = decorator
                .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')))
                .next()
                .unwrap_or_default();
            let arguments = &text[from + 1 + name.len()..];
            let (words, length) = if arguments.starts_with('(') {
                literals(arguments)
            } else {
                (Vec::new(), 0)
            };
            behind = from + 1 + name.len() + length;
            let word = |wanted: &str, first: bool| {
                words
                    .iter()
                    .enumerate()
                    .find(|(at, (name, _))| name == wanted || first && *at == 0 && name.is_empty())
                    .map(|(_, (_, value))| value.clone())
            };
            match name.rsplit('.').next().unwrap_or(name) {
                "keyword" => open.push(("keyword", word("name", true).unwrap_or_default())),
                "not_keyword" | "property" | "cached_property" => open.push(("not", String::new())),
                "library" => {
                    let automatic = word("auto_keywords", false).is_some_and(|on| on == "True");
                    open.push(("library", if automatic { "auto" } else { "" }.to_owned()));
                }
                _ => {}
            }
        } else if let Some(value) = line.strip_prefix("ROBOT_AUTO_KEYWORDS") {
            if value.trim_start_matches([' ', '=']).starts_with("False") {
                marks.push("0\tmanual\t".to_owned());
            }
        } else if line.starts_with("__all__")
            && let Some(list) = text[from..].find(['[', '('])
        {
            let (words, length) = literals(&text[from + list..]);
            let names: Vec<String> = words.into_iter().map(|(_, name)| name).collect();
            marks.push(format!("0\tall\t{}", names.join(",")));
            behind = from + list + length;
        } else if ["def ", "async def ", "class "]
            .iter()
            .any(|word| line.starts_with(word))
        {
            for (mark, value) in open.drain(..) {
                marks.push(format!("{}\t{mark}\t{value}", number + 1));
            }
        }
    }
    (!marks.is_empty()).then(|| marks.join("\n"))
}

/// The texts and words between the brackets that `text` starts with, each with the name in front of
/// `=`, and the length up to the closing bracket.
fn literals(text: &str) -> (Vec<(String, String)>, usize) {
    let mut words = Vec::new();
    let mut name = String::new();
    let mut depth = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (words, at + 1);
                }
            }
            '#' => while chars.next_if(|(_, ch)| *ch != '\n').is_some() {},
            '"' | '\'' => {
                let raw = text[..at].ends_with(['r', 'R']);
                let mut value = String::new();
                while let Some((_, inside)) = chars.next() {
                    if inside == ch {
                        break;
                    }
                    if inside == '\\' && !raw {
                        value.extend(chars.next().map(|(_, escaped)| escaped));
                    } else {
                        value.push(inside);
                    }
                }
                if depth == 1 {
                    words.push((std::mem::take(&mut name), value));
                }
            }
            ch if ch.is_alphabetic() || ch == '_' => {
                let mut word = String::from(ch);
                while let Some((_, ch)) =
                    chars.next_if(|(_, ch)| ch.is_alphanumeric() || *ch == '_')
                {
                    word.push(ch);
                }
                let names = text[at + word.len()..].trim_start().starts_with('=');
                let quotes = matches!(word.as_str(), "r" | "R" | "u" | "b" | "f")
                    && text[at + 1..].starts_with(['"', '\'']);
                if depth == 1 && names {
                    name = word;
                } else if depth == 1 && !quotes {
                    words.push((std::mem::take(&mut name), word));
                }
            }
            ',' if depth == 1 => name.clear(),
            _ => {}
        }
    }
    (words, text.len())
}
