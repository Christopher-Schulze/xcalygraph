//! Projects of dbt: a query below `models/` is the table that `ref('name')` reads, tables outside
//! of the project are named in YAML, and macros are functions of the SQL. References keep how they
//! are looked up (`facts::DBT_NAME`) and are resolved in `src/resolve/dbt.rs`.

use super::jinja::{self, Word};
use super::yaml::Entry;
use crate::domain::facts::{
    DBT_NAME, EnvAccess, EnvRead, Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::FastSet;

/// Names that dbt and Jinja give every file; a project can only replace them for all of its files.
const GIVEN: &[&str] = &[
    "and",
    "as_bool",
    "as_native",
    "as_number",
    "as_text",
    "caller",
    "config",
    "debug",
    "dict",
    "do",
    "doc",
    "elif",
    "else",
    "env_var",
    "fromjson",
    "fromyaml",
    "if",
    "in",
    "is",
    "local_md5",
    "log",
    "namespace",
    "not",
    "or",
    "print",
    "range",
    "ref",
    "return",
    "run_query",
    "set",
    "source",
    "statement",
    "toJson",
    "tojson",
    "toyaml",
    "var",
    "zip",
    "zip_strict",
];

/// Blocks that declare something with a name, and what ends them.
const BLOCKS: [(&str, &str, SymKind); 5] = [
    ("macro", "endmacro", SymKind::Macro),
    ("test", "endtest", SymKind::Macro),
    ("data_test", "enddata_test", SymKind::Macro),
    ("materialization", "endmaterialization", SymKind::Macro),
    ("snapshot", "endsnapshot", SymKind::View),
];

/// Whether a text has tags of Jinja, which only a generator of SQL reads.
pub(super) fn is_generated(text: &str) -> bool {
    ["{{", "{%"]
        .iter()
        .any(|tag| memchr::memmem::find(text.as_bytes(), tag.as_bytes()).is_some())
}

/// The SQL around the tags, each shown value as one word.
pub(super) fn plain(text: &str) -> String {
    jinja::page(text)
}

/// The facts of a `.sql` file behind those of its statements.
pub(super) fn sql(path: &str, text: &str, facts: &mut Facts) {
    let first = facts.symbols.len();
    let model = (first == 0 && is_model(path, text)).then(|| push_model(path, text, facts));
    if model.is_some() {
        // A placeholder of a tag names no table.
        facts
            .refs
            .retain(|reference| reference.name.bytes().any(|byte| byte != b'_'));
        for reference in &mut facts.refs {
            reference.scope = reference.scope.or(model);
        }
    }
    let mut reader = Reader {
        facts,
        scope: model,
        block: None,
        seen: FastSet::default(),
    };
    jinja::each_tag(text, |words, statement| {
        if statement && reader.block(words) {
            return;
        }
        reader.names(words);
    });
    if let Some((symbol, _)) = reader.block {
        let end = text.lines().count().max(1) as u32;
        reader.facts.symbols[symbol as usize].end_line = end;
    }
}

fn push_model(path: &str, text: &str, facts: &mut Facts) -> u32 {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    facts.symbols.push(Symbol {
        kind: Some(SymKind::View),
        name: name.into(),
        line: 1,
        end_line: text.lines().count().max(1) as u32,
        signature: format!("model {name}").as_str().into(),
        exported: true,
        ..Symbol::default()
    });
    (facts.symbols.len() - 1) as u32
}

/// `def model(dbt, session)`: a model that Python computes, with what it reads.
#[cfg(feature = "lang-python")]
pub(super) fn python(path: &str, text: &str, facts: &mut Facts) {
    if !below_models(path) || !text.contains("def model(dbt") {
        return;
    }
    let scope = Some(push_model(path, text, facts));
    for (at, line) in (1_u32..).zip(text.lines()) {
        let words = jinja::expression_words(line, at);
        for (place, word) in words.iter().enumerate() {
            let of_dbt =
                place >= 2 && words[place - 1].text == "." && words[place - 2].text == "dbt";
            let called = words.get(place + 1).is_some_and(|next| next.text == "(");
            if !of_dbt || !called {
                continue;
            }
            let (form, name) = match (word.text, strings(&words[place + 2..]).as_slice()) {
                ("ref", [name]) => ("ref".to_owned(), *name),
                ("ref", [package, name]) => (format!("ref:{package}"), *name),
                ("source", [source, table]) => (format!("source:{source}"), *table),
                _ => continue,
            };
            facts
                .refs
                .push(reference(RefKind::Query, &form, name, scope, at));
        }
    }
}

fn below_models(path: &str) -> bool {
    path.split('/')
        .rev()
        .skip(1)
        .any(|folder| matches!(folder, "models" | "analyses" | "analysis"))
}

/// A file with one query below the folder of the models, or of what is run like one.
fn is_model(path: &str, text: &str) -> bool {
    if !below_models(path) {
        return false;
    }
    let plain = plain(text);
    let mut rest = plain.as_str();
    loop {
        rest = rest.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '(' | '_'));
        rest = if let Some(comment) = rest.strip_prefix("--") {
            comment.split_once('\n').map_or("", |(_, rest)| rest)
        } else if let Some(comment) = rest.strip_prefix("/*") {
            comment.split_once("*/").map_or("", |(_, rest)| rest)
        } else {
            break;
        };
    }
    let word = rest
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    // A model can be nothing but a call of a macro.
    ["select", "with"]
        .iter()
        .any(|start| word.eq_ignore_ascii_case(start))
        || rest.is_empty() && is_generated(text)
}

struct Reader<'f> {
    facts: &'f mut Facts,
    /// The model or the block around a tag.
    scope: Option<u32>,
    /// An open block, with the scope around it and what ends it.
    block: Option<(u32, &'static str)>,
    seen: FastSet<(RefKind, String, String, Option<u32>)>,
}

impl Reader<'_> {
    /// `{% macro cents(column) %}` and its end; false for another statement.
    fn block(&mut self, words: &[Word<'_>]) -> bool {
        let words = match words {
            [
                Word {
                    text: "-" | "+", ..
                },
                rest @ ..,
            ] => rest,
            words => words,
        };
        let Some(tag) = words.first() else {
            return false;
        };
        if let Some((symbol, end)) = self.block
            && tag.text == end
        {
            self.facts.symbols[symbol as usize].end_line = tag.line;
            self.block = None;
            self.scope = None;
            return true;
        }
        let Some(&(word, end, kind)) = BLOCKS.iter().find(|(word, ..)| *word == tag.text) else {
            return false;
        };
        let Some(name) = words.get(1).filter(|name| jinja::is_name(name.text)) else {
            return false;
        };
        let mut signature = format!("{word} {}", name.text);
        for part in words[2..]
            .iter()
            .filter(|part| !matches!(part.text, "-" | "+"))
        {
            signature.push_str(match part.text {
                "," => ", ",
                "=" => "=",
                text => text,
            });
        }
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.text.into(),
            line: tag.line,
            end_line: tag.line,
            signature: crate::domain::facts::clip(&signature, 160).into(),
            exported: true,
            ..Symbol::default()
        });
        let symbol = (self.facts.symbols.len() - 1) as u32;
        self.block = Some((symbol, end));
        self.scope = Some(symbol);
        // `{% macro metafields(lookup="stg_rows") %}`
        for (text, line) in given_strings(words.get(3..).unwrap_or_default()) {
            self.push(RefKind::Query, "argument", text, line);
        }
        true
    }

    /// `ref('rows')`, `source('shop', 'rows')`, `env_var('HOST')` and calls of macros.
    fn names(&mut self, words: &[Word<'_>]) {
        for (at, word) in words.iter().enumerate() {
            if words.get(at + 1).is_none_or(|next| next.text != "(") || !jinja::is_name(word.text) {
                continue;
            }
            let owner = (at >= 2 && words[at - 1].text == ".").then(|| words[at - 2].text);
            let given = owner.is_none_or(|owner| matches!(owner, "builtins" | "dbt"));
            let arguments = strings(&words[at + 2..]);
            match (word.text, arguments.as_slice()) {
                ("ref", [name]) if given => self.push(RefKind::Query, "ref", name, word.line),
                ("ref", [package, name]) if given => {
                    self.push(RefKind::Query, &format!("ref:{package}"), name, word.line);
                }
                ("source", [source, table]) if given => {
                    self.push(
                        RefKind::Query,
                        &format!("source:{source}"),
                        table,
                        word.line,
                    );
                }
                ("env_var", [name, ..]) if given => {
                    self.facts.envs.push(EnvRead {
                        name: (*name).to_owned(),
                        scope: self.scope,
                        line: word.line,
                        access: EnvAccess::Read,
                    });
                }
                ("dispatch", [name, ..]) if owner == Some("adapter") => {
                    self.push(RefKind::Call, "dispatch", name, word.line);
                }
                (name, _) => {
                    let package = owner.filter(|package| {
                        jinja::is_name(package) && (at < 3 || words[at - 3].text != ".")
                    });
                    let form = match package {
                        None if owner.is_none() && !GIVEN.contains(&name) => "macro".to_owned(),
                        Some(package) => format!("macro:{package}"),
                        None => continue,
                    };
                    self.push(RefKind::Call, &form, name, word.line);
                    // `metafields(lookup="stg_rows")`: the macro reads the model that it is given.
                    // `union(source="shop", table="rows")`: the string in front can be the source.
                    let mut before = None;
                    for (text, line) in given_strings(&words[at + 2..]) {
                        let form = before
                            .map_or("argument".to_owned(), |before| format!("argument:{before}"));
                        self.push(RefKind::Query, &form, text, line);
                        before = Some(text);
                    }
                }
            }
        }
    }

    fn push(&mut self, kind: RefKind, form: &str, name: &str, line: u32) {
        let known = (kind, form.to_owned(), name.to_owned(), self.scope);
        if self.seen.insert(known) {
            self.facts
                .refs
                .push(reference(kind, form, name, self.scope, line));
        }
    }
}

fn reference(kind: RefKind, form: &str, name: &str, scope: Option<u32>, line: u32) -> Ref {
    Ref {
        kind,
        name: name.into(),
        qualifier: Some(format!("{DBT_NAME}{form}").as_str().into()),
        scope,
        line,
        arity: NO_ARITY,
        byte: NO_BYTE,
    }
}

/// The strings that a call begins with: `'a', "b", v=2)` gives `a` and `b`.
fn strings<'t>(words: &[Word<'t>]) -> Vec<&'t str> {
    let mut found = Vec::new();
    for pair in words.chunks(2) {
        let Some(text) = jinja::string(&pair[0]) else {
            break;
        };
        found.push(text);
        if pair.get(1).is_none_or(|next| next.text != ",") {
            break;
        }
    }
    found
}

/// The strings that are arguments of a call themselves, positional or by name.
fn given_strings<'t>(words: &[Word<'t>]) -> Vec<(&'t str, u32)> {
    let mut found = Vec::new();
    let mut depth = 0_usize;
    for (at, word) in words.iter().enumerate() {
        match word.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" if depth == 0 => break,
            ")" | "]" | "}" => depth -= 1,
            _ if depth == 0
                && (at == 0 || matches!(words[at - 1].text, "," | "="))
                && words
                    .get(at + 1)
                    .is_none_or(|next| matches!(next.text, "," | ")")) =>
            {
                found.extend(jinja::string(word).map(|text| (text, word.line)));
            }
            _ => {}
        }
    }
    found
}

/// What a YAML file of dbt says about models, tables of sources and macros.
pub(super) fn yaml(entries: &[Entry], facts: &mut Facts) {
    let mut source = "";
    for entry in entries {
        let path: Vec<&str> = entry.path.iter().map(String::as_str).collect();
        let name = entry.value.trim();
        match (path.as_slice(), entry.key.as_str()) {
            (["sources", "[]"], "name") => source = name,
            (["sources", "[]", "tables", "[]"], "name") if !source.is_empty() => {
                facts.symbols.push(Symbol {
                    kind: Some(SymKind::Table),
                    name: name.into(),
                    owner: source.into(),
                    line: entry.line,
                    end_line: entry.line,
                    signature: format!("source {source}.{name}").as_str().into(),
                    exported: true,
                    ..Symbol::default()
                });
            }
            (["models" | "seeds" | "snapshots", "[]"], "name")
            | (["unit_tests", "[]"], "model") => {
                facts
                    .refs
                    .push(reference(RefKind::Value, "ref", name, None, entry.line));
            }
            (["macros", "[]"], "name") => {
                facts
                    .refs
                    .push(reference(RefKind::Value, "macro", name, None, entry.line));
            }
            _ if name.contains("ref(") || name.contains("source(") => {
                let mut reader = Reader {
                    facts,
                    scope: None,
                    block: None,
                    seen: FastSet::default(),
                };
                let words = jinja::expression_words(name, entry.line);
                reader.names(&words);
            }
            _ => {}
        }
    }
}
