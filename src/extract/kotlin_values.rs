//! What the values of Kotlin are where no reader keeps it: types with arguments
//! (`cats: List<Cat>`), the names of loops and lambdas (`for (cat in cats)`, `cats.map { it.dog }`),
//! values that checks prove (`if (pet is Cat)`) and what a lambda gives back. `flow.rs` follows
//! them. Read from the tokens, once for both extraction paths.

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::introduced_names::Names;
use super::paired::Paired;
use crate::domain::facts::{self, Binding, Facts, SourceIdentity, SourceIdentityKind};
use crate::domain::filetype::FileType;
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::type_text::list;

/// Tokens of a type or an expression that are read, characters that are kept.
const LONGEST_VALUE: usize = 256;
const LONGEST_KEPT: usize = 200;

/// Words in front of a brace that open no lambda.
const NO_CALLEE: [&str; 22] = [
    "catch",
    "class",
    "companion",
    "constructor",
    "do",
    "else",
    "enum",
    "finally",
    "for",
    "fun",
    "get",
    "if",
    "in",
    "init",
    "interface",
    "is",
    "object",
    "return",
    "set",
    "try",
    "when",
    "while",
];

/// Functions of the library that take a lambda without a receiver, and those whose receiver
/// `lang::kotlin` reads.
const WITHOUT_RECEIVER: [&str; 34] = [
    "all",
    "also",
    "any",
    "apply",
    "associateBy",
    "associateWith",
    "buildList",
    "buildMap",
    "buildSet",
    "buildString",
    "count",
    "filter",
    "filterNot",
    "find",
    "first",
    "firstOrNull",
    "flatMap",
    "forEach",
    "getOrPut",
    "groupBy",
    "let",
    "map",
    "mapNotNull",
    "none",
    "onEach",
    "run",
    "sequence",
    "sortedBy",
    "sumOf",
    "takeIf",
    "takeUnless",
    "use",
    "with",
    "zip",
];

/// What an expression is.
#[derive(Debug, PartialEq)]
enum Value {
    /// `cats.first().dog`, arguments left out.
    Path(String),
    /// `Fox` of `pet as Fox`.
    Type(String),
}

/// A lambda behind or inside of a call.
struct Lambda {
    /// The token with the name of the call.
    callee: usize,
    /// `*` for the one behind the brackets.
    argument: String,
}

struct Reader<'t> {
    names: Names<'t>,
    fields: String,
    locals: String,
    /// Each call with the one on whose result it is made (`SourceIdentityKind::CallChains`).
    chains: String,
    /// Bindings of the reader whose type the value states.
    stated: Vec<(usize, String)>,
    /// The bodies of `object : Row() { .. }` (`SourceIdentityKind::AnonymousBodies`).
    bodies: String,
    /// Where `it` stands.
    its: Vec<usize>,
    found: Vec<Binding>,
}

pub(super) fn add(text: &str, spans: &Spans, facts: &mut Facts) {
    let code = Paired::new(text, Lexer::new_kt(text.as_bytes()));
    let its = (0..code.count())
        .filter(|&at| code.at(at) == "it")
        .collect();
    let mut reader = Reader {
        its,
        bodies: String::new(),
        stated: Vec::new(),
        names: Names::new(code, FileType::Kotlin),
        fields: String::new(),
        locals: String::new(),
        chains: String::new(),
        found: Vec::new(),
    };
    let scopes = Scopes::new(spans);
    reader.read(&scopes, facts);
    let Reader {
        fields,
        mut locals,
        chains,
        stated,
        found,
        bodies,
        ..
    } = reader;
    for (index, written) in stated {
        let binding = &mut facts.bindings[index];
        binding.declared = true;
        binding.type_name = written.split('<').next().unwrap_or(&written).into();
        locals.push_str(&format!(
            "{}\t{}\t{written}\n",
            binding.value_byte, binding.name
        ));
    }
    facts.bindings.extend(found);
    if let Some(known) = facts
        .source_identities
        .iter_mut()
        .flatten()
        .find(|identity| identity.kind == SourceIdentityKind::CallChains && !chains.is_empty())
    {
        known.identity.push_str(&chains);
    } else if !chains.is_empty() {
        super::call_arguments::push(facts, SourceIdentityKind::CallChains, chains);
    }
    let added: Vec<SourceIdentity> = [
        (SourceIdentityKind::AnonymousBodies, bodies),
        (SourceIdentityKind::WrittenFields, fields),
        (SourceIdentityKind::WrittenLocals, locals),
    ]
    .into_iter()
    .filter(|(_, lines)| !lines.is_empty())
    .map(|(kind, identity)| SourceIdentity {
        kind,
        index: 0,
        identity,
    })
    .collect();
    if !added.is_empty() {
        super::call_arguments::push_all(facts, added);
    }
}

impl<'t> Reader<'t> {
    fn read(&mut self, scopes: &Scopes<'_>, facts: &Facts) {
        // The names whose members are asked for; the others need no binding.
        let mut read: FastSet<&str> = FastSet::default();
        for reference in &facts.refs {
            if let Some(path) = reference.qualifier.as_deref() {
                read.extend(path.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')));
            }
        }
        // Where the bindings of the reader start, by name and line.
        let mut known: FastMap<(&str, u32), usize> = FastMap::default();
        for (index, binding) in facts.bindings.iter().enumerate() {
            known.insert((binding.name.as_str(), binding.line), index);
        }
        for at in 0..self.names.code.count() {
            let word = self.names.code.at(at);
            match word {
                "{" => self.lambda_names(scopes, at),
                "is" => self.checked(scopes, at),
                "fun" => self.result(scopes, facts, at),
                "object" => self.anonymous(at),
                "val" | "var" => {
                    self.reassigned(&known, facts, at);
                    self.property(scopes, facts, at);
                }
                _ if matches!(self.names.code.at(at + 1), "(" | "{" | "<")
                    && self.names.code.is_word(at) =>
                {
                    self.chained(at);
                }
                _ if !self.names.code.is_word(at) => {}
                _ if self.names.code.at(at + 1) == ":" && self.names.code.at(at + 2) != ":" => {
                    self.typed(scopes, facts, &known, at);
                }
                _ if read.contains(word) => {
                    match known.get(&(word, self.names.code.line(at))) {
                        None => self.valued(scopes, at),
                        // `val cats = listOf(Cat())` is known as a call of `listOf`.
                        Some(&index)
                            if !facts.bindings[index].declared
                                && self.names.code.at(at + 1) == "="
                                && let Some((Value::Type(written), _)) = self.value(at + 2) =>
                        {
                            self.stated.push((index, written));
                        }
                        Some(_) => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// `first` behind `cats.filter { it.old }.first()`; the reader of arguments knows the calls
    /// without a lambda in between.
    fn chained(&mut self, at: usize) {
        let code = &self.names.code;
        let mut end = at + 1;
        if code.at(end) == "<" {
            match self.behind_types(end) {
                Some(behind) => end = behind,
                None => return,
            }
        }
        if code.at(end) == "(" {
            end = code.behind(end);
        }
        if code.at(end) != "{" || !self.same_line(end) || self.lambda(end).is_none() {
            return;
        }
        end = code.behind(end);
        while matches!((code.at(end), code.at(end + 1)), ("!", "!") | ("?", ".")) {
            end += if code.at(end) == "?" { 1 } else { 2 };
        }
        if code.at(end) == "."
            && code.is_word(end + 1)
            && matches!(code.at(end + 2), "(" | "{" | "<")
        {
            let line = format!("{}\t{}\n", code.start(end + 1), code.start(at));
            self.chains.push_str(&line);
        }
    }

    fn start(&self, at: usize) -> u32 {
        self.names.code.start(at) as u32
    }

    /// Binds the token `name` to a type or a value between two bytes.
    fn bind(
        &mut self,
        scopes: &Scopes<'_>,
        name: usize,
        value: &Value,
        (from, to): (usize, usize),
    ) {
        let start = self.start(name);
        let (type_name, declared) = match value {
            Value::Path(path) => (format!("{}{path}", facts::TYPEOF_PREFIX), false),
            Value::Type(written) => {
                if written.contains('<') {
                    let name = self.names.code.at(name);
                    self.locals
                        .push_str(&format!("{start}\t{name}\t{written}\n"));
                }
                let head = written.split('<').next().unwrap_or(written);
                (head.trim_end_matches('?').to_owned(), true)
            }
        };
        self.found.push(Binding {
            scope: scopes.at(start as usize),
            name: self.names.code.at(name).into(),
            type_name: type_name.into(),
            line: self.names.code.line(name),
            visibility: Some(from as u32..to as u32),
            value_byte: start,
            declared,
        });
    }

    /// `val cats: List<Cat>`, `fun feed(cats: Map<String, Cat>)`: the arguments of a type.
    fn typed(
        &mut self,
        scopes: &Scopes<'_>,
        facts: &Facts,
        known: &FastMap<(&str, u32), usize>,
        at: usize,
    ) {
        let Some((written, _)) = self.written(at + 2) else {
            return;
        };
        let written = if self.names.code.before(at, 1) == "vararg" {
            format!("Array<{written}>")
        } else {
            written
        };
        if !written.contains(['<', '(']) {
            return;
        }
        let before = self.names.code.before(at, 1);
        let name = self.names.code.at(at);
        let start = self.start(at);
        let scope = scopes.at(start as usize);
        let class = scope.filter(|&scope| facts.symbols[scope as usize].kind().is_type());
        // The reader binds a parameter and a property as well.
        let bound = known.get(&(name, self.names.code.line(at)));
        if let Some(&index) = bound {
            let byte = facts.bindings[index].value_byte;
            self.locals
                .push_str(&format!("{byte}\t{name}\t{written}\n"));
        }
        if let Some(class) = class {
            if matches!(before, "val" | "var") {
                self.fields
                    .push_str(&format!("{class}\t{name}\t{written}\n"));
            }
        } else if bound.is_none() && matches!(before, "val" | "var" | "(" | ",") {
            let (from, to) = (self.names.behind(at), self.names.block_end(at));
            self.bind(scopes, at, &Value::Type(written), (from, to));
        }
    }

    /// Where a value stands and what it is: `120:7:cats.first()`, `120:7:=Cat`.
    fn placed(&self, first: usize, value: Value) -> String {
        let given = match value {
            Value::Path(path) => path,
            Value::Type(written) => format!("={written}"),
        };
        let code = &self.names.code;
        format!("{}:{}:{given}", code.start(first), code.line(first))
    }

    /// The value at a token, or what the lambda of `lazy { .. }` there gives.
    fn initial(&self, first: usize) -> Option<String> {
        let code = &self.names.code;
        if code.at(first) == "lazy" && code.at(first + 1) == "{" {
            let last = code.behind(first + 1).saturating_sub(1);
            let (value, end) = self.value(first + 2)?;
            return (end == last).then(|| self.placed(first + 2, value));
        }
        let (value, _) = self.value(first)?;
        Some(self.placed(first, value))
    }

    /// `private val cats = listOf(Cat())`, `val cat by lazy { Cat() }` in a class: other files read
    /// the property too, so its value is kept with it.
    fn property(&mut self, scopes: &Scopes<'_>, facts: &Facts, at: usize) {
        let code = &self.names.code;
        let name = at + 1;
        let class = scopes
            .at(code.start(at))
            .filter(|&scope| facts.symbols[scope as usize].kind().is_type());
        let (Some(class), true) = (class, matches!(code.at(name + 1), "=" | "by")) else {
            return;
        };
        if let Some(value) = self.initial(name + 2) {
            let line = format!("{class}\t{}\t@{value}\n", code.at(name));
            self.fields.push_str(&line);
        }
    }

    /// `fun load() = Cat()`: what a function without a declared result gives.
    fn result(&mut self, scopes: &Scopes<'_>, facts: &Facts, at: usize) {
        let code = &self.names.code;
        let mut open = at + 1;
        while open < at + LONGEST_VALUE && !matches!(code.at(open), "(" | "{" | "}" | "=" | "") {
            open = match code.at(open) {
                "<" => match self.behind_types(open) {
                    Some(end) => end,
                    None => return,
                },
                _ => open + 1,
            };
        }
        if code.at(open) != "(" || code.at(code.behind(open)) != "=" {
            return;
        }
        let symbol = scopes.at(code.start(open));
        let Some(symbol) =
            symbol.filter(|&symbol| facts.symbols[symbol as usize].kind().is_callable())
        else {
            return;
        };
        if let Some(value) = self.initial(code.behind(open) + 1) {
            let line = format!("{symbol}\t{}\t@{value}\n", facts::LAMBDA_RESULT);
            self.fields.push_str(&line);
        }
    }

    /// The type that starts at a token and the token behind it.
    fn written(&self, first: usize) -> Option<(String, usize)> {
        let code = &self.names.code;
        let mut at = first;
        while matches!(code.at(at), "suspend" | "in" | "out") {
            at += 1;
        }
        let from = at;
        loop {
            if at > first + LONGEST_VALUE {
                return None;
            }
            let listed = code.at(at) == "(";
            if listed {
                at = code.behind(at);
            } else if code.is_word(at) || code.at(at) == "*" {
                at += 1;
                while code.at(at) == "." && code.is_word(at + 1) {
                    at += 2;
                }
                if code.at(at) == "<" {
                    at = self.behind_types(at)?;
                }
            } else {
                return None;
            }
            while code.at(at) == "?" && !matches!(code.at(at + 1), "." | ":") {
                at += 1;
            }
            // `(Row) -> Unit`, `Row.(Int) -> Unit`
            if listed && code.at(at) == "-" && code.at(at + 1) == ">" {
                at += 2;
            } else if code.at(at) == "." && code.at(at + 1) == "(" {
                at += 1;
            } else {
                break;
            }
        }
        let text = code.text.get(code.start(from)..self.names.behind(at - 1))?;
        let text = facts::normalize_space(text);
        (text.len() <= LONGEST_KEPT && !text.contains(['"', '='])).then(|| (text.to_string(), at))
    }

    /// Behind the arguments of a type that start at `open`; nothing for a comparison.
    fn behind_types(&self, open: usize) -> Option<usize> {
        let code = &self.names.code;
        let mut depth = 0_usize;
        let mut at = open;
        while at < code.count().min(open + LONGEST_VALUE) {
            match code.at(at) {
                "<" => depth += 1,
                ">" if code.before(at, 1) == "-" => {}
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                "," | "." | "?" | "*" | "-" | ":" | "&" => {}
                "(" => {
                    at = code.behind(at);
                    continue;
                }
                _ if code.is_word(at) => {}
                _ => return None,
            }
            at += 1;
        }
        None
    }

    /// `object : Row(1), Named { .. }`: calls in the body reach the class behind the colon.
    fn anonymous(&mut self, at: usize) {
        let code = &self.names.code;
        if code.at(at + 1) != ":" || !code.is_word(at + 2) {
            return;
        }
        let mut class = at + 2;
        while code.at(class + 1) == "." && code.is_word(class + 2) {
            class += 2;
        }
        let limit = at + 64;
        let mut open = class + 1;
        while open < limit && open < code.count() && code.at(open) != "{" {
            open = if code.opens(open) {
                code.behind(open)
            } else {
                open + 1
            };
        }
        if code.at(open) != "{" || !code.opens(open) {
            return;
        }
        let last = code.behind(open) - 1;
        self.bodies.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            code.start(open),
            code.start(last) + 1,
            code.line(open),
            code.line(last),
            code.at(class),
        ));
    }

    /// `var pet: Pet = Cat()` that gets another value later is a `Pet`, no `Cat`.
    fn reassigned(&mut self, known: &FastMap<(&str, u32), usize>, facts: &Facts, at: usize) {
        const FURTHEST: usize = 512;
        let code = &self.names.code;
        let name = code.at(at + 1);
        if code.at(at) != "var"
            || code.at(at + 2) != ":"
            || code.at(at + 4) != "="
            || !code.is_word(at + 5)
        {
            return;
        }
        let Some(&index) = known.get(&(name, code.line(at + 1))) else {
            return;
        };
        let (written, made) = (code.at(at + 3), code.at(at + 5));
        if facts.bindings[index].type_name.as_str() != made || written == made {
            return;
        }
        let again = (at + 6..(at + FURTHEST).min(code.count())).any(|at| {
            code.at(at) == name
                && code.at(at + 1) == "="
                && code.at(at + 2) != "="
                && !matches!(code.before(at, 1), "." | "val" | "var" | "(" | ",")
        });
        if again {
            self.stated.push((index, written.to_owned()));
        }
    }

    /// `val cat = cats.first()`, `for (cat in cats)`, `val (cat, dog) = pair`.
    fn valued(&mut self, scopes: &Scopes<'_>, at: usize) {
        let code = &self.names.code;
        let (before, next) = (code.before(at, 1), code.at(at + 1));
        if matches!(before, "val" | "var") && matches!(next, "=" | "by") {
            // `val cat by lazy { Cat() }`
            let lazy = next == "by" && code.at(at + 2) == "lazy" && code.at(at + 3) == "{";
            if next == "by" && !lazy {
                return;
            }
            let Some((value, _)) = self.value(at + 2 + 2 * usize::from(lazy)) else {
                return;
            };
            if let Some(range) = self.names.introduced(at) {
                self.bind(scopes, at, &value, range);
            }
            return;
        }
        let open = self.names.inside[at];
        if open == at || code.at(open) != "(" || !matches!(before, "(" | ",") {
            return;
        }
        let part = (open + 1..at).filter(|&at| code.at(at) == ",").count();
        let outer = code.before(open, 1);
        let (source, item, whole) = match (outer, next) {
            ("for", "in") => (at + 2, true, None),
            ("(", "," | ")") if code.before(open, 2) == "for" => {
                let close = code.behind(open);
                (close + 1, true, Some(part))
            }
            ("val" | "var", "," | ")") if code.at(code.behind(open)) == "=" => {
                (code.behind(open) + 1, false, Some(part))
            }
            _ => return,
        };
        let mut path = match self.value(source) {
            Some((Value::Path(path), _)) => path,
            // `val (cat, dog) = Pair(Cat(), Dog())`
            Some((Value::Type(written), _)) if !item => {
                let taken = written
                    .split_once('<')
                    .and_then(|(_, inner)| inner.strip_suffix('>'))
                    .zip(whole)
                    .and_then(|(inner, part)| Some((*list(inner).get(part)?).to_owned()));
                if let (Some(taken), Some(range)) = (
                    taken.filter(|taken| taken != "*"),
                    self.names.introduced(at),
                ) {
                    self.bind(scopes, at, &Value::Type(taken), range);
                }
                return;
            }
            _ => return,
        };
        if item {
            path.push_str(&format!(".{}", facts::STEP_ITEM));
        }
        if let Some(part) = whole {
            path.push_str(&format!(".{}{part}", facts::STEP_PART));
        }
        if let Some(range) = self.names.introduced(at) {
            self.bind(scopes, at, &Value::Path(path), range);
        }
    }

    /// The expression that starts at a token as a path of names and calls, and the token behind it.
    fn value(&self, first: usize) -> Option<(Value, usize)> {
        let code = &self.names.code;
        let word = code.at(first);
        let (mut path, mut at) = if word == "(" {
            let close = code.behind(first).checked_sub(1)?;
            let (value, end) = self.value(first + 1)?;
            if end != close {
                return None;
            }
            match value {
                Value::Path(path) => (path, close + 1),
                // `(pet as Fox).go()` starts with the type.
                Value::Type(written) => {
                    if !matches!(code.at(close + 1), "." | "?" | "!") {
                        return Some((Value::Type(written), close + 1));
                    }
                    return None;
                }
            }
        } else if code.is_word(first)
            && !NO_CALLEE.contains(&word)
            && !matches!(
                word,
                "null" | "true" | "false" | "throw" | "super" | "typealias"
            )
            && !word.starts_with(|ch: char| ch.is_ascii_digit())
        {
            (word.to_owned(), first + 1)
        } else {
            return None;
        };
        while at < first + LONGEST_VALUE && path.len() < LONGEST_KEPT {
            match (code.at(at), code.at(at + 1)) {
                (".", _) if code.is_word(at + 1) => {
                    path.push('.');
                    path.push_str(code.at(at + 1));
                    at += 2;
                }
                ("?", ".") => at += 1,
                ("!", "!") => at += 2,
                ("(", _) if let Some(written) = self.made(&path, at) => {
                    let end = code.behind(at);
                    if !matches!(code.at(end), "." | "?" | "!" | "[") {
                        return Some((Value::Type(written), end));
                    }
                    return None;
                }
                ("(", _) if self.same_line(at) => {
                    // `mutableListOf<Cat>()` and `load<Cat>()` keep nothing of their arguments.
                    if !path.ends_with("()") {
                        path.push_str("()");
                    }
                    at = code.behind(at);
                }
                ("<", _) if let Some(end) = self.behind_types(at) => {
                    if !matches!(code.at(end), "(" | "{") {
                        break;
                    }
                    if let Some(kind) = made_list(&path) {
                        let written = code.text.get(code.start(at)..self.names.behind(end - 1))?;
                        let end = code.behind(end);
                        let whole = !matches!(code.at(end), "." | "?" | "!");
                        return whole.then(|| (Value::Type(format!("{kind}{written}")), end));
                    }
                    at = end;
                }
                ("{", _) if self.same_line(at) && self.lambda(at).is_some() => {
                    if !path.ends_with("()") {
                        path.push_str("()");
                    }
                    at = code.behind(at);
                }
                ("[", _) if self.same_line(at) => {
                    path.push_str("[]");
                    at = code.behind(at);
                }
                ("as", _) => {
                    let from = at + 1 + usize::from(code.at(at + 1) == "?");
                    let (written, end) = self.written(from)?;
                    return Some((Value::Type(written), self.behind_else(end)));
                }
                // `Dog() to Fox()`
                ("to", _) if self.same_line(at) => {
                    let first = constructed(&path)?;
                    let (Value::Path(second), end) = self.value(at + 1)? else {
                        return None;
                    };
                    let second = constructed(&second)?;
                    return Some((Value::Type(format!("Pair<{first}, {second}>")), end));
                }
                ("?", ":") => {
                    at = self.behind_else(at);
                    break;
                }
                _ => break,
            }
        }
        // `a + b`, `a == b` are other values.
        let ends =
            matches!(code.at(at), "" | ")" | "]" | "}" | "," | ";" | "else") || !self.same_line(at);
        ends.then_some((Value::Path(path), at))
    }

    /// `List<Cat>` of `listOf(Cat(), Cat())` with its bracket at `open`.
    fn made(&self, name: &str, open: usize) -> Option<String> {
        let single = match name {
            "Pair" => return self.paired(open),
            "mutableStateOf" => "State",
            "MutableStateFlow" => "StateFlow",
            _ => made_list(name).filter(|kind| *kind != "Map")?,
        };
        let mut arguments = self.names.code.arguments(open).into_iter().map(|part| {
            let (Value::Path(path), end) = self.value(part.start)? else {
                return None;
            };
            (end == part.end).then(|| constructed(&path).map(str::to_owned))?
        });
        let first = arguments.next()??;
        arguments
            .all(|other| other.as_deref() == Some(first.as_str()))
            .then(|| format!("{single}<{first}>"))
    }

    fn paired(&self, open: usize) -> Option<String> {
        let parts = self.names.code.arguments(open);
        let mut kinds = parts.into_iter().map(|part| {
            let (Value::Path(path), _) = self.value(part.start)? else {
                return None;
            };
            constructed(&path).map(str::to_owned)
        });
        let (first, second) = (kinds.next()?, kinds.next()?);
        let kind = |kind: Option<String>| kind.unwrap_or_else(|| "*".to_owned());
        (first.is_some() || second.is_some())
            .then(|| format!("Pair<{}, {}>", kind(first), kind(second)))
    }

    /// Behind `?: return` and the other values that stand in for none.
    fn behind_else(&self, at: usize) -> usize {
        let code = &self.names.code;
        if code.at(at) != "?" || code.at(at + 1) != ":" {
            return at;
        }
        let mut at = at + 2;
        let from = at;
        while at < code.count().min(from + LONGEST_VALUE)
            && !matches!(code.at(at), ")" | "]" | "}" | "," | ";")
            && (at == from || self.same_line(at))
        {
            at = if code.opens(at) {
                code.behind(at)
            } else {
                at + 1
            };
        }
        at
    }

    fn same_line(&self, at: usize) -> bool {
        at > 0 && self.names.code.line(at) == self.names.code.line(at - 1)
    }

    /// The call that takes the lambda at `brace`; nothing for the body of a declaration.
    fn lambda(&self, brace: usize) -> Option<Lambda> {
        let code = &self.names.code;
        let last = brace.checked_sub(1)?;
        let named = |at: usize| {
            let word = code.at(at);
            (code.is_word(at)
                && !NO_CALLEE.contains(&word)
                && !self.is_declared(at)
                && !word.starts_with(|ch: char| ch.is_ascii_digit()))
            .then_some(at)
        };
        let before_types = |close: usize| {
            let mut depth = 0_usize;
            (close.saturating_sub(LONGEST_VALUE)..=close)
                .rev()
                .find(|&at| {
                    depth += usize::from(code.at(at) == ">");
                    depth = depth.saturating_sub(usize::from(code.at(at) == "<"));
                    depth == 0
                })
        };
        match code.at(last) {
            ")" => {
                let open = *code.partner.get(last)? as usize;
                let mut callee = open.checked_sub(1)?;
                if code.at(callee) == ">" {
                    callee = before_types(callee)?.checked_sub(1)?;
                }
                Some(Lambda {
                    callee: named(callee)?,
                    argument: "*".to_owned(),
                })
            }
            ">" => Some(Lambda {
                callee: named(before_types(last)?.checked_sub(1)?)?,
                argument: "*".to_owned(),
            }),
            "(" | "," => {
                let open = self.names.inside[brace];
                if open == brace || code.at(open) != "(" {
                    return None;
                }
                let argument = code
                    .arguments(open)
                    .iter()
                    .position(|argument| argument.contains(&brace))?;
                Some(Lambda {
                    callee: named(open.checked_sub(1)?)?,
                    argument: argument.to_string(),
                })
            }
            _ => Some(Lambda {
                callee: named(last)?,
                argument: "*".to_owned(),
            }),
        }
    }

    /// Whether the name is one that a declaration states: `fun feed(..) {`, `class Cat {`,
    /// `fun load(): Cat {`, `object : Cat() {`.
    fn is_declared(&self, name: usize) -> bool {
        let code = &self.names.code;
        let around = self.names.inside[name];
        for at in (name.saturating_sub(LONGEST_VALUE)..name).rev() {
            if self.names.inside[at] != around && self.names.inside[at] != at {
                // Inside of a bracket in front of the name.
                if around != name && at == around {
                    return false;
                }
                continue;
            }
            match code.at(at) {
                "fun" | "class" | "interface" | "object" | "constructor" => return true,
                "{" | "}" | ";" | "=" => return false,
                _ if code.line(at) != code.line(at + 1)
                    && !matches!(code.at(at), "," | ":" | ")" | "(" | ".")
                    && !matches!(code.at(at + 1), ":" | "." | "?") =>
                {
                    return false;
                }
                _ => {}
            }
        }
        false
    }

    /// The parameters of a lambda, `it` where it names none, and what it gives back.
    fn lambda_names(&mut self, scopes: &Scopes<'_>, brace: usize) {
        let Some(Lambda { callee, argument }) = self.lambda(brace) else {
            return;
        };
        let code = &self.names.code;
        let close = code.behind(brace).saturating_sub(1);
        let mut arrow = None;
        let mut at = brace + 1;
        while at < close.min(brace + 48) {
            match (code.at(at), code.at(at + 1)) {
                ("-", ">") => {
                    arrow = Some(at);
                    break;
                }
                ("," | ":" | "?" | "." | "<" | ">" | "_", _) => at += 1,
                ("(", _) => at = code.behind(at),
                _ if code.is_word(at) => at += 1,
                _ => break,
            }
        }
        let body = arrow.map_or(brace + 1, |arrow| arrow + 2);
        let range = (code.start(body), code.start(close));
        let taker = format!(
            "{}{},#arg{argument}x",
            facts::CHAIN_QUALIFIER_PREFIX,
            code.at(callee)
        );
        let scope = scopes.at(code.start(brace));
        let mut names: Vec<(usize, String)> = Vec::new();
        match arrow {
            Some(arrow) => {
                for (place, part) in code.parts(brace + 1..arrow).into_iter().enumerate() {
                    if code.at(part.start) == "(" {
                        // `{ (key, value) -> .. }`
                        for (inner, name) in code.arguments(part.start).into_iter().enumerate() {
                            names.push((name.start, format!("{taker}{place}/{inner}")));
                        }
                    } else if part.len() == 1 {
                        names.push((part.start, format!("{taker}{place}")));
                    }
                }
            }
            None if self
                .its
                .get(self.its.partition_point(|&it| it < body))
                .is_some_and(|&it| it < close) =>
            {
                names.push((brace, format!("{taker}0")));
            }
            None => {}
        }
        // `build { go() }` can have a receiver that the declaration of `build` states.
        let handed = code.at(callee);
        if handed.starts_with(char::is_lowercase) && !WITHOUT_RECEIVER.contains(&handed) {
            self.found.push(Binding {
                scope,
                name: "this".into(),
                type_name: format!(
                    "{}{}{handed}",
                    facts::KOTLIN_RECEIVER_PREFIX,
                    facts::KOTLIN_RECEIVER_OF
                )
                .into(),
                line: code.line(brace),
                visibility: Some(range.0 as u32..range.1 as u32),
                value_byte: code.start(brace) as u32,
                declared: false,
            });
        }
        for (name, type_name) in names {
            let text = if name == brace { "it" } else { code.at(name) };
            self.found.push(Binding {
                scope,
                name: text.into(),
                type_name: type_name.into(),
                line: code.line(name),
                visibility: Some(range.0 as u32..range.1 as u32),
                value_byte: code.start(name) as u32,
                declared: false,
            });
        }
        // The last statement is the value.
        let mut last = body;
        let mut at = body;
        while at < close {
            if at > body
                && (!self.same_line(at) && !matches!(code.at(at), "." | "?" | ":")
                    || code.before(at, 1) == ";")
            {
                last = at;
            }
            at = if code.opens(at) {
                code.behind(at)
            } else {
                at + 1
            };
        }
        if let Some((value, end)) = self.value(last)
            && end == close
        {
            let given = self.placed(last, value);
            let line = format!(
                "{}\t{}\t{given}\n",
                code.start(callee),
                facts::LAMBDA_RESULT
            );
            self.locals.push_str(&line);
        }
    }

    /// `if (pet is Cat) { .. }`, `pet is Cat && ..`, `when (pet) { is Cat -> .. }` and
    /// `if (pet !is Cat) return`.
    fn checked(&mut self, scopes: &Scopes<'_>, at: usize) {
        let code = &self.names.code;
        let Some((written, end)) = self.written(at + 1) else {
            return;
        };
        let written = Value::Type(written);
        if matches!(code.before(at, 1), "{" | "}" | ";")
            || !self.same_line(at)
            || code.before(at, 1) == ","
        {
            // A branch of `when (pet)`.
            let block = self.names.inside[at];
            let Some(close) = block.checked_sub(1).filter(|_| block < at) else {
                return;
            };
            if code.at(close) != ")" || code.at(end) != "-" {
                return;
            }
            let open = code.partner[close] as usize;
            let subject = close.saturating_sub(1);
            if open
                .checked_sub(1)
                .is_none_or(|when| code.at(when) != "when")
                || !code.is_word(subject)
                || !matches!(code.before(subject, 1), "(" | "val")
            {
                return;
            }
            let range = self.names.lambda(end + 2);
            self.bind_checked(scopes, subject, at, &written, range);
            return;
        }
        let negated = code.before(at, 1) == "!";
        let Some(subject) = at.checked_sub(1 + usize::from(negated)) else {
            return;
        };
        if !code.is_word(subject) || code.before(subject, 1) == "." {
            return;
        }
        // `pet is Cat && pet.go()`
        if !negated && code.at(end) == "&" && code.at(end + 1) == "&" {
            let (_, to) = self.names.lambda(end + 2);
            self.bind_checked(scopes, subject, at, &written, (code.start(end), to));
        }
        let code = &self.names.code;
        let open = self.names.inside[at];
        if open == at || code.at(open) != "(" || code.before(open, 1) != "if" {
            return;
        }
        let plain = !(open..code.behind(open)).any(|at| code.at(at) == "|");
        let close = code.behind(open);
        if !plain {
            return;
        }
        let behind = |at: usize| {
            if code.at(at) == "{" {
                code.start(code.behind(at).saturating_sub(1))
            } else {
                self.names.line_end(at)
            }
        };
        if !negated {
            let to = behind(close);
            self.bind_checked(
                scopes,
                subject,
                at,
                &written,
                (self.names.behind(end - 1), to),
            );
        } else if matches!(
            code.at(close + usize::from(code.at(close) == "{")),
            "return" | "throw" | "continue" | "break"
        ) && !(open..close).any(|at| code.at(at) == "&")
        {
            let from = behind(close);
            let to = self.names.block_end(open);
            self.bind_checked(scopes, subject, at, &written, (from, to));
        }
    }

    /// Binds the name at `subject` as it is known behind the check at `at`.
    fn bind_checked(
        &mut self,
        scopes: &Scopes<'_>,
        subject: usize,
        at: usize,
        value: &Value,
        range: (usize, usize),
    ) {
        if range.0 >= range.1 {
            return;
        }
        self.bind(scopes, subject, value, range);
        // The check stands behind other bindings of the name.
        let (line, byte) = (self.names.code.line(at), self.start(at));
        if let Some(binding) = self.found.last_mut() {
            (binding.line, binding.value_byte) = (line, byte);
        }
    }
}

/// `Cat` of `Cat()`.
fn constructed(path: &str) -> Option<&str> {
    let name = path.strip_suffix("()")?;
    (name.starts_with(char::is_uppercase)
        && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_'))
    .then_some(name)
}

/// The list that a function of the library makes: `List` of `mutableListOf`.
fn made_list(name: &str) -> Option<&'static str> {
    Some(match name {
        "listOf" | "mutableListOf" | "arrayListOf" | "emptyList" | "ArrayList"
        | "listOfNotNull" | "LinkedList" | "ArrayDeque" => "List",
        "setOf" | "mutableSetOf" | "hashSetOf" | "emptySet" | "HashSet" | "LinkedHashSet" => "Set",
        "mapOf" | "mutableMapOf" | "hashMapOf" | "emptyMap" | "HashMap" | "LinkedHashMap"
        | "ConcurrentHashMap" => "Map",
        "arrayOf" | "emptyArray" => "Array",
        "sequenceOf" | "emptySequence" => "Sequence",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Facts {
        let record = crate::domain::corpus::FileRecord {
            path: "a.kt".to_owned(),
            size: text.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: crate::domain::role::Role::Src,
            file_type: Some(FileType::Kotlin),
        };
        crate::extract::extract(&record, text.as_bytes())
    }

    /// What the names of `code` hold in a function, as `name type`.
    fn held(code: &str) -> Vec<String> {
        let facts = read(&format!(
            "fun f(cats: List<Cat>, pet: Any) {{\n{code}\n}}\n"
        ));
        facts
            .bindings
            .iter()
            .filter(|binding| binding.visibility.is_some() && &*binding.name != "this")
            .map(|binding| {
                let written = binding
                    .type_name
                    .trim_start_matches(facts::CHAIN_QUALIFIER_PREFIX);
                format!("{} {written}", binding.name)
            })
            .collect()
    }

    #[test]
    fn names_know_what_they_hold() {
        let mut wrong: Vec<String> = Vec::new();
        for (code, expected) in [
            (
                "val cat = cats.first { it.old }; cat.go()",
                &["it first,#arg*x0", "cat typeof:cats.first()"][..],
            ),
            (
                "val cat = cats[0]!!.next(1)?.dog; cat.go()",
                &["cat typeof:cats[].next().dog"],
            ),
            ("val cat = pet as? Cat ?: return; cat.go()", &["cat Cat"]),
            ("val pair = Cat() to Dog(); pair.first.go()", &["pair Pair"]),
            (
                "val (cat, dog) = load(); dog.go()",
                &["dog typeof:load().#part1"],
            ),
            ("for (cat in cats) cat.go()", &["cat typeof:cats.#item"]),
            (
                "cats.each(1) { cat, at -> cat.go() }",
                &["cat each,#arg*x0", "at each,#arg*x1"],
            ),
            (
                "cats.each({ (key, cat) -> cat.go() }, 1)",
                &["key each,#arg0x0/0", "cat each,#arg0x0/1"],
            ),
            ("if (pet is Cat) pet.go()", &["pet Cat"]),
            ("when (pet) { is Cat -> pet.go() }", &["pet Cat"]),
            ("if (pet is Cat || old) pet.go()", &[]),
            ("val cat = a + b; cat.go()", &["cat typeof:a + b"]),
        ] {
            let (mut held, mut wanted) = (held(code), expected.to_vec());
            held.sort_unstable();
            wanted.sort_unstable();
            if held != wanted {
                wrong.push(format!("{code}: {held:?}, not {wanted:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Cut, nested and repeated text ends, and no lambda makes a pass over the whole file.
    #[test]
    fn repeated_text_is_read_once() {
        let started = std::time::Instant::now();
        for part in [
            "a { it ",
            "a.b { ",
            "a { (k, v) -> ",
            "val a = b.c { ",
            "a: List<",
            "a: (B) -> ",
            "if (a is B) { ",
            "when (a) { is B -> ",
            "for ((a, b) in c) { ",
            "listOf(",
            "a to ",
            "a ?: ",
            "fun a() = ",
            "val a by lazy { ",
            "a.b().c[0]!!.",
            "with(a) { ",
            "a as B ",
            "<",
            "a<B>(",
        ] {
            let text = part.repeat(4_000);
            let mut facts = Facts::default();
            add(&text, &Vec::new(), &mut facts);
            assert!(facts.bindings.len() <= 8 * 4_000, "{part}");
        }
        assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
    }
}
