//! Types of C# names that no declaration states: `var x = (Row)y`, `var x = store.Open()`,
//! `foreach (var x in rows)` and the parameters of a lambda. One pass over the tokens of a file.

use super::code_tokens::{Reading, code_tokens};
use super::constant_reads::Scopes;
use super::engine::{Spans, type_name};
use super::token_text::TokenText;
use crate::domain::dotnet_text::gives_its_type;
use crate::domain::facts::{
    self, Binding, EnvAccess, EnvRead, Facts, FieldName, Fields, Ref, RefKind,
};
use crate::domain::hash::FastMap;

/// More tokens than a type has that anybody writes in front of a lambda.
const LONGEST_TYPE: usize = 40;

/// Methods of a collection whose result holds the same items.
const KEEPS_ITEMS: [&str; 13] = [
    "AsEnumerable",
    "Distinct",
    "OrderBy",
    "OrderByDescending",
    "Reverse",
    "Skip",
    "SkipWhile",
    "Take",
    "TakeWhile",
    "ThenBy",
    "ToArray",
    "ToList",
    "Where",
];

/// What a `(` belongs to while its arguments are read.
struct Open {
    at: usize,
    /// The call, `services.AddStore`; nothing for a group or another bracket.
    callee: Option<String>,
    argument: usize,
}

struct Words<'t>(TokenText<'t>);

/// `Rows` of `Rows`, `this.Rows` and `this.Rows()`; nothing for a member of another object.
fn own_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix("this.").unwrap_or(path);
    let name = name.trim_end_matches("()");
    (!name.is_empty() && !name.contains('.')).then_some(name)
}

/// Puts a declaration that starts with `#if` in front of its attributes on the line behind it.
fn behind_conditions(source: &str, symbols: &mut [facts::Symbol]) {
    if !source.contains("#if") {
        return;
    }
    let lines: Vec<&str> = source.lines().collect();
    for symbol in symbols {
        let starts = |line: u32| {
            let line = lines.get((line as usize).checked_sub(1)?)?.trim_start();
            Some(line.starts_with("#if"))
        };
        while symbol.line < symbol.end_line && starts(symbol.line) == Some(true) {
            symbol.line += 1;
        }
    }
}

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.0
    }
}

/// Adds the call of every `new(..)` whose class the declaration around it names, and gives by its
/// place that class as it is written: `Store<Row>`.
pub(super) fn add_made(source: &str, spans: &Spans, facts: &mut Facts) -> Vec<(u32, String)> {
    let mut made = Vec::new();
    if !source.contains("new(") && !source.contains("new (") {
        return made;
    }
    let words = Words(TokenText::new(
        source,
        code_tokens(source.as_bytes(), Reading::CSharp),
    ));
    let scopes = Scopes::new(spans);
    // Whether each open bracket is a call or the body of a lambda, where a `return` is none of the
    // member around it.
    let mut inner: Vec<bool> = Vec::new();
    for at in 1..words.tokens.len() {
        match words.at(at) {
            "(" => {
                let member = (!inner.contains(&true)).then_some((&scopes, &*facts));
                if let Some((start, end)) = words.target_type(at, member) {
                    let token = words.tokens[at - 1];
                    let written =
                        words.tokens[start].start as usize..words.tokens[end].end as usize;
                    facts.refs.push(Ref {
                        kind: RefKind::Call,
                        name: words.at(start).into(),
                        qualifier: Some(facts::CONSTRUCTED.into()),
                        scope: scopes.at(token.start as usize),
                        line: token.line,
                        arity: words.arity(at),
                        byte: token.start,
                    });
                    made.push((token.start, source[written].to_owned()));
                }
                inner.push(true);
            }
            "{" => inner.push(words.at(at - 1) == ">" && words.at(at.saturating_sub(2)) == "="),
            ")" | "}" => {
                inner.pop();
            }
            _ => {}
        }
    }
    made
}

pub(super) fn add(path: &str, source: &str, spans: &Spans, facts: &mut Facts) {
    let tokens = code_tokens(source.as_bytes(), Reading::CSharp);
    let words = Words(TokenText::new(source, tokens));
    if path.ends_with("aml.cs") {
        words.page_elements(&Scopes::new(spans), facts);
    }
    // `new Row(1)` beside a method `Row`: the class is meant.
    for reference in &mut facts.refs {
        if reference.kind == RefKind::Call
            && reference.qualifier.is_none()
            && source
                .get(..reference.byte as usize)
                .and_then(|before| before.trim_end().strip_suffix("new"))
                .is_some_and(|before| {
                    !before.ends_with(|ch: char| ch.is_alphanumeric() || ch == '_')
                })
        {
            reference.qualifier = Some(facts::CONSTRUCTED.into());
        }
    }
    if let Some(package) = words.main_namespace(spans) {
        words.other_namespaces(spans, &package, facts);
        facts.package = (!package.is_empty()).then_some(package);
    }
    let scopes = Scopes::new(spans);
    behind_conditions(source, &mut facts.symbols);
    let elements = words.elements();
    // `Row` of `Row row = new(..)`, by the place of the `new`.
    let made: std::collections::HashMap<u32, crate::domain::name::Name> = facts
        .refs
        .iter()
        .filter(|reference| reference.qualifier.as_deref() == Some(facts::CONSTRUCTED))
        .map(|reference| (reference.byte, reference.name))
        .collect();
    let mut found: Vec<Binding> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "(" => open.push(Open {
                at,
                callee: words.callee(at).or_else(|| {
                    let before = words.tokens.get(at.checked_sub(1)?)?;
                    Some(made.get(&before.start)?.to_string())
                }),
                argument: 0,
            }),
            "[" | "{" => open.push(Open {
                at,
                callee: None,
                argument: 0,
            }),
            ")" | "]" | "}" => {
                open.pop();
            }
            "," => {
                if let Some(call) = open.last_mut() {
                    call.argument += 1;
                }
            }
            // `var (row, count) = Load();`, `foreach (var (name, row) in rows)`
            "var" if words.at(at + 1) == "(" => {
                let Some(end) = words.behind(at + 1) else {
                    continue;
                };
                let whole = match words.at(end) {
                    "=" => words
                        .value(end + 1, &elements)
                        .filter(|(value, declared)| !declared && value.contains(['(', '.']))
                        .map(|(value, _)| value),
                    "in" => words
                        .path(end + 1)
                        .map(|path| format!("{path}.{}", facts::STEP_ITEM)),
                    _ => None,
                };
                let Some(whole) = whole else {
                    continue;
                };
                let whole = whole.trim_start_matches(facts::TYPEOF_PREFIX);
                // `(a, (b, c))` is left out.
                for (part, name) in (at + 2..end).step_by(2).enumerate() {
                    if !words.is_word(name) || !matches!(words.at(name + 1), "," | ")") {
                        break;
                    }
                    if words.at(name) != "_" {
                        let (prefix, step) = (facts::TYPEOF_PREFIX, facts::STEP_PART);
                        let type_name = format!("{prefix}{whole}.{step}{part}");
                        found.push(words.binding(&scopes, name, type_name, false, None));
                    }
                }
            }
            "var" if words.at(at + 2) == "=" => {
                if let Some((type_name, declared)) = words.value(at + 3, &elements) {
                    found.push(words.binding(&scopes, at + 1, type_name, declared, None));
                }
            }
            "var" if words.at(at + 2) == "in" => {
                let known = words.collection(at + 3).and_then(|name| elements.get(name));
                let element = match known {
                    Some(Some(element)) => Some(type_name(element)),
                    // `foreach (var row in Model.Rows)`: the declaration of `Rows` tells, and the
                    // arguments of a dictionary.
                    _ => words
                        .path(at + 3)
                        .map(|path| format!("{}{path}.{}", facts::TYPEOF_PREFIX, facts::STEP_ITEM)),
                };
                let element = element.unwrap_or_else(|| facts::PATTERN_BINDING.to_owned());
                found.push(words.binding(&scopes, at + 1, element, false, None));
            }
            "=" if words.at(at + 1) == ">" && words.joined(at) => {
                let object = open.last().map(|open| open.at);
                let object = object.filter(|&object| words.at(object) == "{");
                if let Some(Open {
                    callee: Some(callee),
                    argument,
                    ..
                }) = words.lambda_call(at, &open)
                {
                    let body = words.body(at + 2);
                    for (index, name) in words.parameters(at).into_iter().enumerate() {
                        let steps = callee.replace('.', ",");
                        let type_name = format!(
                            "{}{steps},{}{argument}x{index}",
                            facts::CHAIN_QUALIFIER_PREFIX,
                            facts::STEP_CLOSURE_PARAMETER
                        );
                        let visible = Some(body.clone());
                        found.push(words.binding(&scopes, name, type_name, false, visible));
                    }
                } else if let Some((callee, member)) = words.given_member(at, &open) {
                    let body = words.body(at + 2);
                    for (index, name) in words.parameters(at).into_iter().enumerate() {
                        let type_name = format!(
                            "{}{callee},{}{member}x{index}",
                            facts::CHAIN_QUALIFIER_PREFIX,
                            facts::STEP_CLOSURE_PARAMETER
                        );
                        let visible = Some(body.clone());
                        found.push(words.binding(&scopes, name, type_name, false, visible));
                    }
                } else if let Some(stated) = words.lambda_type(at, object) {
                    let body = words.body(at + 2);
                    for (index, name) in words.parameters(at).into_iter().enumerate() {
                        let type_name = format!(
                            "{}={stated},{}0x{index}",
                            facts::CHAIN_QUALIFIER_PREFIX,
                            facts::STEP_CLOSURE_PARAMETER
                        );
                        let visible = Some(body.clone());
                        found.push(words.binding(&scopes, name, type_name, false, visible));
                    }
                }
            }
            _ => {}
        }
    }
    for binding in found {
        // Two lambdas on one line can have a parameter of the same name.
        let known = facts.bindings.iter_mut().find(|known| {
            known.name == binding.name
                && known.line == binding.line
                && known.scope == binding.scope
                && known.visibility == binding.visibility
        });
        match known {
            // The grammar gives `foreach (var x in rows)` the type `var`.
            Some(known) if &*known.type_name == "var" => *known = binding,
            Some(_) => {}
            None => facts.bindings.push(binding),
        }
    }
    words.settings(&scopes, facts);
    words.generated(&scopes, facts);
    words.page_context(&scopes, facts);
}

impl<'t> Words<'t> {
    /// `Configuration["REDIS_ADDR"]` and `config.GetValue<string>("REDIS_ADDR")`: ASP.NET hands the
    /// environment on under the same names. A name with `:` is a section of a settings file.
    fn settings(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let known = facts.envs.len();
        for at in 1..self.tokens.len() {
            let holder = |at: usize| {
                self.at(at).to_ascii_lowercase().ends_with("config")
                    || self.at(at).to_ascii_lowercase().ends_with("configuration")
            };
            let place = match self.at(at) {
                "[" if holder(at - 1) => at + 1,
                "GetValue" if at > 1 && self.at(at - 1) == "." && holder(at - 2) => {
                    let open = match self.at(at + 1) {
                        "<" => self.behind_types(at + 1),
                        _ => Some(at + 1),
                    };
                    match open.filter(|&open| self.at(open) == "(") {
                        Some(open) => open + 1,
                        None => continue,
                    }
                }
                _ => continue,
            };
            let name = self
                .at(place)
                .strip_prefix('"')
                .and_then(|name| name.strip_suffix('"'));
            let upper =
                |byte: u8| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_';
            let Some(name) = name.filter(|name| {
                name.len() > 1
                    && name.starts_with(|ch: char| ch.is_ascii_uppercase())
                    && name.bytes().all(upper)
            }) else {
                continue;
            };
            if !matches!(self.at(place + 1), "]" | ")" | ",") {
                continue;
            }
            let token = self.tokens[place];
            facts.envs.push(EnvRead {
                name: name.to_owned(),
                scope: scopes.at(token.start as usize),
                line: token.line,
                access: EnvAccess::Read,
            });
        }
        if facts.envs.len() > known {
            facts.envs.sort_by(|a, b| {
                (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
            });
        }
    }

    /// Properties that a source generator writes: `Name` for a field `_name` marked with
    /// `[ObservableProperty]`, `SaveCommand` for a method `Save` marked with `[RelayCommand]`.
    fn generated(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut at = 0;
        while at < self.tokens.len() {
            if self.at(at) != "[" {
                at += 1;
                continue;
            }
            // All attribute lists in front of one member.
            let first = at;
            while self.at(at) == "[" {
                let Some(behind) = self.behind(at) else {
                    return;
                };
                at = behind;
            }
            let marked = |mark: &str| (first..at).any(|at| self.at(at) == mark);
            let (field, command) = (marked("ObservableProperty"), marked("RelayCommand"));
            if !field && !command {
                continue;
            }
            let end = (at..self.tokens.len())
                .find(|&at| matches!(self.at(at), ";" | "=" | "{" | "("))
                .unwrap_or(self.tokens.len());
            let Some(name) = end.checked_sub(1).filter(|&name| self.is_word(name)) else {
                continue;
            };
            let written = self.at(name);
            if command {
                let stem = written.strip_suffix("Async").unwrap_or(written);
                let line = self.tokens[name].line;
                let method = facts
                    .symbols
                    .iter()
                    .find(|it| *it.name == *written && it.line <= line && line <= it.end_line);
                if let Some(owner) = method.and_then(|method| method.parent) {
                    let made = format!("{stem}Command");
                    add_field(facts, owner, made, "IRelayCommand".to_owned());
                }
                continue;
            }
            let made = property_of(written);
            // Two classes of a file can have a field of the same name.
            let class = scopes.at(self.tokens[name].start as usize);
            let known = facts.fields.iter().find_map(|group| {
                let place = group
                    .names
                    .iter()
                    .position(|it| it.text() == Some(written))
                    .filter(|_| Some(group.owner) == class)?;
                Some((
                    group.owner,
                    group.types.get(place).cloned().unwrap_or_default(),
                ))
            });
            if let Some((owner, type_name)) = known.filter(|_| made != written) {
                add_field(facts, owner, made, type_name);
            }
        }
    }

    /// Names in the code behind a page that can be elements of its markup: `Title.Text = ""`.
    fn page_elements(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let hidden = self.locals(scopes);
        let mut initializers: Vec<bool> = Vec::new();
        for at in 0..self.tokens.len() {
            match self.at(at) {
                "{" => initializers.push(self.initializes(at)),
                "}" => {
                    initializers.pop();
                }
                _ => {}
            }
            let before = |steps: usize| at.checked_sub(steps).map_or("", |at| self.at(at));
            let this = before(1) == "." && before(2) == "this";
            let next = self.at(at + 1);
            let read = matches!(next, "." | "?" | "!" | "=" | "," | ")" | ";" | "+");
            if before(1) == "." && !this || !read || !self.is_word(at) || self.at(at) == "this" {
                continue;
            }
            // `new Card { Title = "" }` sets a member of the card.
            if next == "=" && initializers.last() == Some(&true) && matches!(before(1), "{" | ",") {
                continue;
            }
            let token = self.tokens[at];
            let Some(scope) = scopes.at(token.start as usize) else {
                continue;
            };
            if !this && hidden.contains(&(scope, self.at(at))) {
                continue;
            }
            facts.refs.push(Ref {
                kind: RefKind::Value,
                name: self.at(at).into(),
                qualifier: Some(format!("{}element", facts::XAML_NAME).into()),
                scope: Some(scope),
                line: token.line,
                arity: facts::NO_ARITY,
                byte: token.start,
            });
        }
    }

    /// Whether the brace at `at` opens the initializer of an object: `new Row(1) {`, `row with {`.
    fn initializes(&self, at: usize) -> bool {
        let mut at = at;
        while let Some(before) = at.checked_sub(1) {
            match self.at(before) {
                "new" | "with" => return true,
                ")" | "]" => {
                    // Back over the arguments.
                    let mut depth = 0_usize;
                    let open = (0..=before).rev().find(|&at| {
                        match self.at(at) {
                            ")" | "]" => depth += 1,
                            "(" | "[" => depth -= 1,
                            _ => {}
                        }
                        depth == 0
                    });
                    let Some(open) = open else { return false };
                    at = open;
                }
                "." | "<" | ">" | "," | "?" => at = before,
                _ if self.is_word(before) => at = before,
                _ => return false,
            }
        }
        false
    }

    /// Locals and parameters of each method: `var a`, `out Row a`, `is Row a`, `var (a, b)`,
    /// `a =>`, `(a, b) =>`.
    fn locals(&self, scopes: &Scopes<'_>) -> std::collections::HashSet<(u32, &'t str)> {
        const WORDS: [&str; 18] = [
            "return", "new", "await", "in", "is", "as", "throw", "yield", "case", "when", "and",
            "or", "not", "else", "do", "goto", "ref", "out",
        ];
        let mut found = std::collections::HashSet::new();
        let mut open: Vec<usize> = Vec::new();
        let arrow = |at: usize| self.at(at) == "=>" || self.at(at) == "=" && self.at(at + 1) == ">";
        let mut note = |at: usize| {
            if let Some(scope) = scopes.at(self.tokens[at].start as usize) {
                found.insert((scope, self.at(at)));
            }
        };
        for at in 0..self.tokens.len() {
            match self.at(at) {
                "(" => open.push(at),
                ")" => {
                    let Some(start) = open.pop() else { continue };
                    let before = start.checked_sub(1).map_or("", |at| self.at(at));
                    if before == "var" || arrow(at + 1) {
                        (start + 1..at)
                            .filter(|&at| self.is_word(at) && matches!(self.at(at + 1), "," | ")"))
                            .for_each(&mut note);
                    }
                }
                _ if self.is_word(at) => {
                    let next = self.at(at + 1);
                    let ends = matches!(next, "=" | ";" | "in" | "," | ")");
                    let typed = at.checked_sub(1).is_some_and(|before| {
                        let word = self.at(before);
                        self.is_word(before) && !WORDS.contains(&word)
                            || matches!(word, ">" | "]")
                            || word == "?" && matches!(next, "=" | ";" | "in")
                    });
                    if arrow(at + 1) || ends && typed {
                        note(at);
                    }
                }
                _ => {}
            }
        }
        found
    }

    /// The type that a container is asked for in the statement at `at`: `Get<Main>();`.
    fn service(&self, at: usize) -> Option<&'t str> {
        let end = (at..self.tokens.len()).find(|&at| matches!(self.at(at), ";" | "}" | "="))?;
        let asked = end.checked_sub(5)?;
        let shape = [asked, asked + 2, asked + 3, asked + 4].map(|at| self.at(at));
        (asked > at && shape == ["<", ">", "(", ")"] && self.is_word(asked + 1))
            .then(|| self.at(asked + 1))
    }

    /// `DataContext = new Main()` gives the page of a XAML file the start of its bindings: a field
    /// `page_context` of the class.
    fn page_context(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "DataContext" | "BindingContext")
                || self.at(at + 1) != "="
                || self.at(at + 2) == "="
            {
                continue;
            }
            // `new Window { DataContext = main }` sets that of another page.
            let mut end = at + 2;
            while end < self.tokens.len() && !matches!(self.at(end), ";" | "," | "}") {
                end = match self.at(end) {
                    "(" | "[" | "{" => self.behind(end).unwrap_or(self.tokens.len()),
                    _ => end + 1,
                };
            }
            let before = at.checked_sub(1).map_or("", |at| self.at(at));
            let named = at.checked_sub(2).map_or("", |at| self.at(at));
            let own = self.at(end) == ";" && (before != "." || named == "this");
            let Some(scope) = scopes.at(self.tokens[at].start as usize).filter(|_| own) else {
                continue;
            };
            let class =
                std::iter::successors(Some(scope), |&scope| facts.symbols[scope as usize].parent)
                    .find(|&scope| facts.symbols[scope as usize].kind().is_type());
            let value = at + 2;
            let type_name = if self.at(value) == "new" && self.is_word(value + 1) {
                let end = (value + 1..self.tokens.len())
                    .find(|&at| !self.is_word(at) && self.at(at) != ".")
                    .unwrap_or(value + 1);
                (value + 1..end).map(|at| self.at(at)).collect::<String>()
            } else if let Some(service) = self.service(value) {
                // `Ioc.Default.GetRequiredService<Main>()`
                service.to_owned()
            } else if self.is_word(value) && matches!(self.at(value + 1), ";" | "}") {
                let name = self.at(value);
                let bound = facts
                    .bindings
                    .iter()
                    .find(|it| it.scope == Some(scope) && *it.name == *name && it.declared);
                let field = facts.fields.iter().find_map(|group| {
                    let place = group.names.iter().position(|it| it.text() == Some(name))?;
                    group.types.get(place).cloned()
                });
                match (bound, field) {
                    (Some(bound), _) => bound.type_name.to_string(),
                    (None, Some(field)) => field,
                    _ => continue,
                }
            } else {
                continue;
            };
            let Some(class) = class.filter(|_| !type_name.is_empty()) else {
                continue;
            };
            // Two contexts of different types prove none.
            let known = facts.fields.iter_mut().find_map(|group| {
                let own = group.owner == class;
                let place = group
                    .names
                    .iter()
                    .position(|it| it.text() == Some("page_context"));
                group.types.get_mut(place.filter(|_| own)?)
            });
            match known {
                Some(known) if *known != type_name => known.clear(),
                Some(_) => {}
                None => add_field(facts, class, "page_context".to_owned(), type_name),
            }
        }
    }

    /// The namespace that holds most symbols of a file with several of them, empty for the global
    /// one: helpers for the compiler (`namespace System.Runtime.CompilerServices`) often stand in front of the code.
    fn main_namespace(&self, spans: &Spans) -> Option<String> {
        let mut found: Vec<(String, usize)> = Vec::new();
        let mut at = 0;
        while at < self.tokens.len() {
            if self.at(at) != "namespace" {
                at += 1;
                continue;
            }
            let open = (at..self.tokens.len()).find(|&next| matches!(self.at(next), "{" | ";"))?;
            let name: String = (at + 1..open).map(|part| self.at(part)).collect();
            let end = if self.at(open) == "{" {
                self.behind(open)?
            } else {
                self.tokens.len()
            };
            let bytes = self.tokens[at].start as usize..self.tokens[end - 1].end as usize;
            let symbols = spans.iter().filter(|span| bytes.contains(&span.0)).count();
            match found.iter_mut().find(|(known, _)| *known == name) {
                Some((_, count)) => *count += symbols,
                None => found.push((name, symbols)),
            }
            at = end;
        }
        // What stands in no block belongs to the global namespace.
        let inside: usize = found.iter().map(|(_, count)| count).sum();
        if !found.is_empty() && inside < spans.len() {
            found.push((String::new(), spans.len() - inside));
        }
        if found.len() < 2 {
            return None;
        }
        let most = found.iter().map(|(_, count)| *count).max()?;
        found
            .into_iter()
            .rev()
            .find(|(_, count)| *count == most)
            .map(|(name, _)| name)
    }

    /// Notes the types that stand in another namespace than the main one of the file.
    fn other_namespaces(&self, spans: &Spans, main: &str, facts: &mut Facts) {
        let mut blocks: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for at in (0..self.tokens.len()).filter(|&at| self.at(at) == "namespace") {
            let open = (at..self.tokens.len()).find(|&next| matches!(self.at(next), "{" | ";"));
            let Some(open) = open.filter(|&open| self.at(open) == "{") else {
                continue;
            };
            let end = self.behind(open).unwrap_or(self.tokens.len());
            let name = (at + 1..open).map(|part| self.at(part)).collect();
            let bytes = self.tokens[at].start as usize..self.tokens[end - 1].end as usize;
            blocks.push((bytes, name));
        }
        let mut stated: Vec<facts::SourceIdentity> =
            facts.source_identities.take().map_or(Vec::new(), Vec::from);
        for (index, (span, symbol)) in (0_u32..).zip(spans.iter().zip(&facts.symbols)) {
            if symbol.parent.is_some() || !symbol.kind().is_type() {
                continue;
            }
            let around = blocks
                .iter()
                .rev()
                .find(|(bytes, _)| bytes.contains(&span.0));
            let own = around.map_or("", |(_, name)| name.as_str());
            if own != main {
                stated.push(facts::SourceIdentity {
                    kind: facts::SourceIdentityKind::OtherNamespace,
                    index,
                    identity: own.to_owned(),
                });
            }
        }
        facts.source_identities = (!stated.is_empty()).then(|| stated.into_boxed_slice());
    }

    /// The type of the value that starts at `start`, and whether the text states it.
    fn value(
        &self,
        start: usize,
        elements: &FastMap<&str, Option<&str>>,
    ) -> Option<(String, bool)> {
        let awaits = self.at(start) == "await";
        let start = start + usize::from(awaits);
        if let Some(plain) = self.plain_value(start) {
            return Some((plain.to_owned(), true));
        }
        if self.at(start) == "(" {
            let end = self.behind(start)?;
            let written =
                &self.text[self.tokens[start].end as usize..self.tokens[end - 1].start as usize];
            let value = self.is_word(end) || self.at(end) == "(";
            return (value && !matches!(self.at(end), "as" | "is" | "switch") && is_type(written))
                .then(|| (cast_type(written), true));
        }
        if !self.is_word(start) {
            return None;
        }
        let mut path = String::new();
        let made = self.at(start) == "new";
        let start = start + usize::from(made);
        let mut stated;
        let mut index = start;
        loop {
            if !self.is_word(index) {
                return None;
            }
            let name = self.at(index);
            path.push_str(name);
            index += 1;
            stated = None::<&str>.or_else(|| {
                let end = (self.at(index) == "<").then(|| self.behind_types(index))??;
                (self.at(end) == "(").then_some(())?;
                let single = gives_its_type(name)
                    .then(|| self.single(index, end))
                    .flatten();
                index = end;
                single
            });
            if self.at(index) == "(" {
                path.push_str("()");
                index = self.behind(index)?;
            }
            if self.at(index) == "!" {
                index += 1;
            }
            if self.at(index) == "?" && self.at(index + 1) == "." {
                index += 1;
            }
            if self.at(index) != "." {
                break;
            }
            path.push('.');
            index += 1;
        }
        // `using (var row = Open())`
        let used = (4..=6).any(|steps| {
            start
                .checked_sub(steps)
                .is_some_and(|at| self.at(at) == "(" && at > 0 && self.at(at - 1) == "using")
        });
        if made {
            // `new Row()` alone is a binding of the grammar, except in `using (..)`.
            if !path.contains("().") {
                let single = used && self.at(index) == ")";
                return path
                    .strip_suffix("()")
                    .filter(|_| single)
                    .map(|name| (type_name(name), false));
            }
            path.insert_str(0, "new ");
        }
        let end = match self.at(index) {
            ")" if used => ";",
            end => end,
        };
        match end {
            "[" if self.behind(index).is_some_and(|end| self.at(end) == "as") => {
                // `all[key] as Row<Cell>`
                let start = self.behind(index)?;
                let end = (start..self.tokens.len()).find(|&at| self.at(at) == ";")?;
                let written =
                    &self.text[self.tokens[start].end as usize..self.tokens[end].start as usize];
                is_type(written).then(|| (cast_type(written), true))
            }
            "as" => {
                let end = (index + 1..self.tokens.len()).find(|&at| self.at(at) == ";")?;
                let written =
                    &self.text[self.tokens[index].end as usize..self.tokens[end].start as usize];
                is_type(written).then(|| (cast_type(written), true))
            }
            ";" if stated.is_some() => stated.map(|name| (type_name(name), false)),
            // `Model.Rows[i]`
            "[" if !path.contains('(')
                && self.behind(index).is_some_and(|end| self.at(end) == ";") =>
            {
                match own_name(&path).and_then(|name| elements.get(name)) {
                    Some(element) => (*element).map(|element| (type_name(element), false)),
                    None => {
                        let (prefix, item) = (facts::TYPEOF_PREFIX, facts::STEP_ITEM);
                        Some((format!("{prefix}{path}.{item}"), false))
                    }
                }
            }
            // `rows.First(x => x.Id == id)`
            ";" if own_name(path.rsplit_once('.').map_or("", |(list, _)| list)).is_some()
                && let Some((
                    collection,
                    "First()" | "FirstOrDefault()" | "Single()" | "SingleOrDefault()" | "Last()"
                    | "LastOrDefault()" | "Find()" | "ElementAt()",
                )) = path.rsplit_once('.')
                && let Some(Some(element)) =
                    elements.get(collection.rsplit('.').next()?.trim_end_matches("()")) =>
            {
                Some((type_name(element), false))
            }
            // `var next = level + 1;`
            "+" | "-"
                if self.at(index + 2) == ";"
                    && (self.is_word(index + 1)
                        || self.at(index + 1).bytes().all(|byte| byte.is_ascii_digit())) =>
            {
                let (prefix, step) = (facts::TYPEOF_PREFIX, facts::STEP_SHIFT);
                Some((format!("{prefix}{path}.{step}"), false))
            }
            ";" if awaits => {
                let (prefix, step) = (facts::TYPEOF_PREFIX, facts::STEP_AWAIT);
                Some((format!("{prefix}{path}.{step}"), false))
            }
            // `var row = found ?? new Row();` has the type of `found`.
            "?" if self.at(index + 1) == "?" && self.at(index + 2) != "=" => {
                if path.ends_with("()") {
                    Some((path, false))
                } else {
                    Some((format!("{}{path}", facts::TYPEOF_PREFIX), false))
                }
            }
            ";" if path.ends_with("()") => Some((path, false)),
            ";" if path.contains('.') || !matches!(&*path, "default" | "null" | "this") => {
                Some((format!("{}{path}", facts::TYPEOF_PREFIX), false))
            }
            _ => None,
        }
    }

    /// The type of `"a"`, `true`, `5` and `typeof(Row)` alone: overloads tell them apart.
    fn plain_value(&self, start: usize) -> Option<&'static str> {
        if self.at(start) == "typeof" {
            let end = self.behind(start + 1)?;
            return (self.at(end) == ";").then_some("Type");
        }
        if self.at(start + 1) != ";" {
            return None;
        }
        match self.at(start) {
            "true" | "false" => Some("bool"),
            text if text.starts_with(['"', '@', '$']) && text.ends_with('"') => Some("string"),
            text if text.starts_with(|ch: char| ch.is_ascii_digit()) => text
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then_some("int"),
            _ => None,
        }
    }

    /// The collection of a `foreach` that the class itself declares: `rows`, `this.Load()`. The
    /// `Rows` of another object can hold something else than those of this file.
    fn collection(&self, start: usize) -> Option<&'t str> {
        let mut index = start + usize::from(self.at(start) == "await");
        if self.at(index) == "this" && self.at(index + 1) == "." {
            index += 2;
        }
        let name = self.at(index);
        if !self.is_word(index) {
            return None;
        }
        index += 1;
        if self.at(index) == "(" {
            index = self.behind(index)?;
        }
        (self.at(index) == ")").then_some(name)
    }

    /// `Model.Rows` of `foreach (var row in Model.Rows.OrderBy(r => r.Id))`, `store.Load().#await`
    /// of `foreach (var row in await store.Load())`.
    fn path(&self, start: usize) -> Option<String> {
        let mut path = String::new();
        let awaits = self.at(start) == "await";
        let mut index = start + usize::from(awaits);
        loop {
            let name = self.at(index);
            if !self.is_word(index) || is_keyword(name) && name != "this" {
                return None;
            }
            index += 1;
            let called = self.at(index) == "(";
            if called {
                index = self.behind(index)?;
            }
            if !called || !KEEPS_ITEMS.contains(&name) {
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(name);
                if called {
                    path.push_str("()");
                }
            }
            while matches!(self.at(index), "!" | "?") {
                index += 1;
            }
            match self.at(index) {
                "." => index += 1,
                ")" => {
                    if awaits {
                        path.push('.');
                        path.push_str(facts::STEP_AWAIT);
                    }
                    return (!path.is_empty()).then_some(path);
                }
                _ => return None,
            }
        }
    }

    /// The element type of every name the file declares with one type of element:
    /// `IEnumerable<Row> rows`, `Row[] rows`, `List<Row> Load()`.
    fn elements(&self) -> FastMap<&'t str, Option<&'t str>> {
        let mut elements: FastMap<&str, Option<&str>> = FastMap::default();
        for index in 1..self.tokens.len() {
            if !self.is_word(index) {
                continue;
            }
            let element = match self.at(index - 1) {
                ">" => (index.saturating_sub(64)..index - 1)
                    .rev()
                    .find(|&open| self.at(open) == "<" && self.behind_types(open) == Some(index))
                    .filter(|&open| open > 0 && self.is_word(open - 1))
                    // `Dictionary<string, Row> rows` beside a `List<Cell> rows` tells nothing.
                    .map(|open| self.single(open, index)),
                "]" if index >= 3 && self.at(index - 2) == "[" && self.is_word(index - 3) => {
                    Some(Some(self.at(index - 3)))
                }
                _ => None,
            };
            if let Some(element) = element {
                elements
                    .entry(self.at(index))
                    .and_modify(|known| *known = known.filter(|known| Some(*known) == element))
                    .or_insert(element);
            }
        }
        elements
    }

    /// `services.AddStore` in front of the `(` at `open`.
    fn callee(&self, open: usize) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        let mut end = open;
        loop {
            let mut name = end.checked_sub(1)?;
            let mut call = end != open && self.at(name) == ")";
            if call {
                name = self.before(name)?.checked_sub(1)?;
            }
            if self.at(name) == ">" {
                name = self.before_types(name)?;
            }
            if !self.is_word(name) || is_keyword(self.at(name)) {
                return None;
            }
            let shown = if std::mem::take(&mut call) { "()" } else { "" };
            parts.push(format!("{}{shown}", self.at(name)));
            let Some(mut before) = name.checked_sub(1) else {
                break;
            };
            if self.at(before) != "." {
                // `new Row(cell => cell.Go())`, `new Rows().Each(row => row.Go())`
                if self.at(before) == "new" && parts.len() > 1 {
                    let first = parts.pop()?;
                    parts.push(format!("new {first}"));
                }
                break;
            }
            if before > 0 && matches!(self.at(before - 1), "?" | "!") {
                before -= 1;
            }
            end = before;
        }
        parts.reverse();
        Some(parts.join("."))
    }

    /// The number of arguments between the brackets of a call.
    fn arity(&self, open: usize) -> u8 {
        let mut count = u8::from(self.at(open + 1) != ")");
        let mut at = open + 1;
        while at < self.tokens.len() && self.at(at) != ")" {
            at = match self.at(at) {
                "(" | "[" | "{" => match self.behind(at) {
                    Some(behind) => behind,
                    None => return facts::NO_ARITY,
                },
                "<" => self.behind_types(at).unwrap_or(at + 1),
                "," => {
                    count = count.saturating_add(1).min(facts::NO_ARITY - 1);
                    at + 1
                }
                _ => at + 1,
            };
        }
        count
    }

    /// The name in front of the type arguments that end at `close`.
    fn before_types(&self, close: usize) -> Option<usize> {
        (close.saturating_sub(64)..close)
            .rev()
            .find(|&start| self.at(start) == "<" && self.behind_types(start) == Some(close + 1))?
            .checked_sub(1)
    }

    /// Where `Store<Row>` starts and ends in `Store<Row> rows = new(..)`,
    /// `Store<Row> Rows { get; } = new(..)`, `Store<Row> Make() => new(..)` and with
    /// `return new(..)` in such a method, where `open` is the bracket. Without the symbols a
    /// `return` tells nothing: it can end a lambda.
    fn target_type(
        &self,
        open: usize,
        member: Option<(&Scopes<'_>, &Facts)>,
    ) -> Option<(usize, usize)> {
        let made = open.checked_sub(1).filter(|&made| self.at(made) == "new")?;
        let before = made.checked_sub(1)?;
        if self.at(before) == "return" {
            let (scopes, facts) = member?;
            let scope = scopes.at(self.tokens[made].start as usize)?;
            let method = facts.symbols.get(scope as usize)?;
            let first = self
                .tokens
                .partition_point(|token| token.line < method.line);
            let name = (first..made).find(|&at| {
                self.at(at) == &*method.name && matches!(self.at(at + 1), "(" | "<" | "{")
            })?;
            let item = before > 0 && self.at(before - 1) == "yield";
            return self.type_before(name, item);
        }
        let mut name = match self.at(before) {
            "=" => before.checked_sub(1)?,
            ">" if self.at(before.checked_sub(1)?) == "=" => before.checked_sub(2)?,
            _ => return None,
        };
        if matches!(self.at(name), ")" | "}") {
            name = self.before(name)?.checked_sub(1)?;
        }
        if self.at(name) == ">" {
            name = self.before_types(name)?;
        }
        self.type_before(name, false)
    }

    /// Where `Store<Row>` starts and ends in `Lib.Store<Row>? rows`, whose name is at `name`. Of an
    /// `async Task<Store>` and with `item` of a list it is the type in the brackets.
    fn type_before(&self, name: usize, item: bool) -> Option<(usize, usize)> {
        if !self.is_word(name) || is_keyword(self.at(name)) {
            return None;
        }
        let mut end = name.checked_sub(1)?;
        if self.at(end) == "?" {
            end = end.checked_sub(1)?;
        }
        let mut start = end;
        if self.at(end) == ">" {
            start = self.before_types(end)?;
        }
        let waited = matches!(self.at(start), "Task" | "ValueTask")
            && (start.saturating_sub(12)..start)
                .rev()
                .take_while(|&at| !matches!(self.at(at), ";" | "{" | "}"))
                .any(|at| self.at(at) == "async");
        if (item || waited) && start < end {
            (start, end) = (start + 2, end - 1);
            if self.at(end) == ">" {
                start = self.before_types(end)?;
            } else if start != end {
                return None;
            }
        }
        (self.is_word(start) && !is_keyword(self.at(start))).then_some((start, end))
    }

    /// The call that takes the lambda with its `=>` at `arrow`.
    fn lambda_call<'o>(&self, arrow: usize, open: &'o [Open]) -> Option<&'o Open> {
        let first = match self.at(arrow.checked_sub(1)?) {
            ")" => self.before(arrow - 1)?,
            _ => arrow - 1,
        };
        let before = first.checked_sub(1)?;
        let before = if matches!(self.at(before), "async" | "static") {
            before.checked_sub(1)?
        } else {
            before
        };
        matches!(self.at(before), "(" | "," | ":").then(|| open.last())?
    }

    /// What tells the type of a lambda that no call takes: `@options.Loaded` of
    /// `options.Loaded += (row, count) =>`, `Action<Row>` of `Action<Row> run = row =>`.
    /// `object` is the bracket of the initializer around the lambda.
    fn lambda_type(&self, arrow: usize, object: Option<usize>) -> Option<String> {
        let first = match self.at(arrow.checked_sub(1)?) {
            ")" => self.before(arrow - 1)?,
            _ => arrow - 1,
        };
        let mut sign = first.checked_sub(1)?;
        if matches!(self.at(sign), "async" | "static") {
            sign = sign.checked_sub(1)?;
        }
        if self.at(sign) != "=" {
            return None;
        }
        let text = |from: usize, to: usize| {
            &self.text[self.tokens[from].start as usize..self.tokens[to].end as usize]
        };
        if sign > 1 && self.at(sign - 1) == "+" {
            let last = sign - 2;
            let mut from = last;
            while from > 1 && self.at(from - 1) == "." && self.is_word(from - 2) {
                from -= 2;
            }
            return self.is_word(from).then(|| format!("@{}", text(from, last)));
        }
        // `options.Loaded = row => ..`
        if sign > 2 && self.at(sign - 2) == "." && self.is_word(sign - 1) {
            let last = sign - 1;
            let mut from = last;
            while from > 1 && self.at(from - 1) == "." && self.is_word(from - 2) {
                from -= 2;
            }
            let path = from == 0 || self.at(from - 1) != ".";
            return (path && self.is_word(from)).then(|| format!("@{}", text(from, last)));
        }
        // `new Options<Row> { Read = row => .. }`
        if sign > 2
            && self.is_word(sign - 1)
            && matches!(self.at(sign - 2), "{" | ",")
            && let Some(object) = object
        {
            let mut end = object.checked_sub(1)?;
            if self.at(end) == ")" {
                end = self.before(end)?.checked_sub(1)?;
            }
            let mut start = end;
            if self.at(end) == ">" {
                start = self.before_types(end)?;
            }
            while start > 1 && self.at(start - 1) == "." && self.is_word(start - 2) {
                start -= 2;
            }
            let made = self.is_word(start) && start > 0 && self.at(start - 1) == "new";
            return made.then(|| format!("@new {}().{}", text(start, end), self.at(sign - 1)));
        }
        // The name, and the type in front of it.
        let last = sign.checked_sub(2).filter(|_| self.is_word(sign - 1))?;
        let mut from = last;
        if self.at(last) == ">" {
            let mut depth = 0_usize;
            from = (0..=last).rev().take(LONGEST_TYPE).find(|&at| {
                depth += usize::from(self.at(at) == ">");
                depth -= usize::from(self.at(at) == "<");
                depth == 0
            })?;
            from = from.checked_sub(1)?;
        }
        while from > 1 && self.at(from - 1) == "." && self.is_word(from - 2) {
            from -= 2;
        }
        let written = text(from, last);
        let named = written.starts_with(|ch: char| ch.is_uppercase());
        (named && !written.contains('\n')).then(|| written.to_owned())
    }

    /// The call in `Add(new() { Done = row => .. })` and the place of the object with the member that
    /// the lambda goes to: `0.Done`.
    fn given_member(&self, arrow: usize, open: &[Open]) -> Option<(String, String)> {
        let [.., call, object] = open else {
            return None;
        };
        let callee = call.callee.as_ref()?;
        let arguments = object.at.checked_sub(1).filter(|&at| self.at(at) == ")")?;
        let made = self.before(arguments)?.checked_sub(1)?;
        if self.at(object.at) != "{"
            || self.at(made) != "new"
            || !matches!(self.at(made.checked_sub(1)?), "(" | ",")
        {
            return None;
        }
        let first = match self.at(arrow.checked_sub(1)?) {
            ")" => self.before(arrow - 1)?,
            _ => arrow - 1,
        };
        let mut sign = first.checked_sub(1)?;
        if matches!(self.at(sign), "async" | "static") {
            sign = sign.checked_sub(1)?;
        }
        let member = sign.checked_sub(1)?;
        let whole = self.at(sign) == "="
            && self.is_word(member)
            && matches!(self.at(member.checked_sub(1)?), "{" | ",");
        whole.then(|| {
            let steps = callee.replace('.', ",");
            (steps, format!("{}.{}", call.argument, self.at(member)))
        })
    }

    /// The parameters without a type of the lambda with its `=>` at `arrow`.
    fn parameters(&self, arrow: usize) -> Vec<usize> {
        if self.at(arrow - 1) != ")" {
            return if self.is_word(arrow - 1) && self.at(arrow - 1) != "_" {
                vec![arrow - 1]
            } else {
                Vec::new()
            };
        }
        let Some(open) = self.before(arrow - 1) else {
            return Vec::new();
        };
        let names: Vec<usize> = (open + 1..arrow - 1).step_by(2).collect();
        let plain = names
            .iter()
            .all(|&name| self.is_word(name) && (name + 1 == arrow - 1 || self.at(name + 1) == ","));
        if plain { names } else { Vec::new() }
    }

    /// The bytes of the lambda body that starts at `start`.
    fn body(&self, start: usize) -> std::ops::Range<u32> {
        let mut end = start;
        while end < self.tokens.len() {
            match self.at(end) {
                "," | ";" | ")" | "]" | "}" => break,
                "(" | "[" | "{" => match self.behind(end) {
                    Some(behind) => end = behind,
                    None => break,
                },
                _ => end += 1,
            }
        }
        let from = self.tokens.get(start).map_or(0, |token| token.start);
        let to = end
            .checked_sub(1)
            .and_then(|last| self.tokens.get(last))
            .map_or(from, |token| token.end);
        from..to
    }
}

/// `Name`, the property that `[ObservableProperty]` makes of a field `_name`, `m_name` or `name`.
pub fn property_of(field: &str) -> String {
    let bare = field.strip_prefix("m_").unwrap_or(field);
    let mut letters = bare.trim_start_matches('_').chars();
    letters
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(letters)
        .collect()
}

fn add_field(facts: &mut Facts, owner: u32, name: String, type_name: String) {
    let known = facts.fields.iter_mut().find(|group| group.owner == owner);
    match known {
        Some(group) => {
            if !group.names.iter().any(|it| it.text() == Some(&name)) {
                group.types.resize(group.names.len(), String::new());
                group.names.push(FieldName::Text(name));
                group.types.push(type_name);
            }
        }
        None => facts.fields.push(Fields {
            owner,
            names: vec![FieldName::Text(name)],
            types: vec![type_name],
        }),
    }
}

/// `Row`, `a.Row<Cell>?`, `Row[]`, nothing with an operator or a call.
/// The type of a cast, with its arguments where it has some: `Handler<Row>` is no `Handler`.
fn cast_type(written: &str) -> String {
    let written = written.trim().trim_end_matches('?');
    if written.ends_with('>') {
        format!("{}{written}", facts::FULL_TYPE_PREFIX)
    } else {
        type_name(written)
    }
}

fn is_type(text: &str) -> bool {
    let text = text.trim();
    text.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
        && text.chars().all(|ch| {
            ch.is_alphanumeric()
                || matches!(ch, '_' | '.' | '<' | '>' | ',' | ' ' | '?' | '[' | ']')
        })
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "while"
            | "for"
            | "foreach"
            | "switch"
            | "return"
            | "using"
            | "lock"
            | "catch"
            | "when"
            | "await"
            | "in"
            | "is"
            | "as"
            | "and"
            | "or"
            | "not"
            | "typeof"
            | "nameof"
            | "sizeof"
            | "default"
            | "checked"
            | "unchecked"
            | "fixed"
            | "new"
            | "base"
            | "this"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(body: &str) -> Vec<(String, String)> {
        let mut facts = Facts::default();
        add_made(body, &Vec::new(), &mut facts);
        add("", body, &Vec::new(), &mut facts);
        facts
            .bindings
            .iter()
            .map(|binding| (binding.name.to_string(), binding.type_name.to_string()))
            .collect()
    }

    #[test]
    fn a_lambda_for_a_new_without_a_name_belongs_to_the_declared_type() {
        for (code, class) in [
            ("Store a = new(b => b.Go());", Some("Store")),
            ("Lib.Store<Row>? a = new(b => b.Go());", Some("Store")),
            ("Store A { get; } = new(1, b => b.Go());", Some("Store")),
            ("Store A => new(b => b.Go());", Some("Store")),
            ("Store A<T>(int c) => new(b => b.Go());", Some("Store")),
            ("a.B = new(b => b.Go());", None),
            ("a = new(b => b.Go());", None),
            ("return new(b => b.Go());", None),
        ] {
            let step = format!(",{}", facts::STEP_CLOSURE_PARAMETER);
            let found = types(code).into_iter().find(|(name, _)| name == "b");
            let found = found.and_then(|(_, written)| {
                let (callee, _) = written.rsplit_once(&step)?;
                Some(
                    callee
                        .trim_start_matches(facts::CHAIN_QUALIFIER_PREFIX)
                        .to_owned(),
                )
            });
            assert_eq!(found.as_deref(), class, "{code}");
        }
    }

    #[test]
    fn values_tell_the_type_of_a_name() {
        let chain = facts::CHAIN_QUALIFIER_PREFIX;
        for (code, expected) in [
            ("var a = (Row)b;", Some(("a", "Row".to_owned()))),
            (
                "var a = b.c as Row<Cell>;",
                Some(("a", "type:Row<Cell>".to_owned())),
            ),
            (
                "var a = p.GetRequiredService<IStore>();",
                Some(("a", "IStore".to_owned())),
            ),
            (
                "var a = await s.Open(1, f(2)).Read();",
                Some(("a", "typeof:s.Open().Read().#await".to_owned())),
            ),
            ("var a = s.Rows;", Some(("a", "typeof:s.Rows".to_owned()))),
            (
                "List<Row<A>> rows; var a = x.rows.First(b => b.c);",
                Some(("a", "x.rows.First()".to_owned())),
            ),
            ("var a = b + c;", Some(("a", "typeof:b.#shift".to_owned()))),
            ("var a = (b + c) * d;", None),
            ("var a = b < c;", None),
            ("var a = new Row();", None),
            (
                "var a = new Row(1).With(b).Load();",
                Some(("a", "new Row().With().Load()".to_owned())),
            ),
            (
                "List<Row> rows; foreach (var a in this.rows) {}",
                Some(("a", "Row".to_owned())),
            ),
            (
                "List<Row> rows; foreach (var a in x.rows) {}",
                Some(("a", "typeof:x.rows.#item".to_owned())),
            ),
            (
                "Row[] Load(); foreach (var a in Load()) {}",
                Some(("a", "Row".to_owned())),
            ),
            (
                "List<Row> rows; List<Cell> rows; foreach (var a in rows) {}",
                Some(("a", "typeof:rows.#item".to_owned())),
            ),
            (
                "foreach (var a in x.Rows.Where(b => b.c)!.ToList()) {}",
                Some(("a", "typeof:x.Rows.#item".to_owned())),
            ),
            (
                "foreach (var a in x.Rows.Select(b => b.c)) {}",
                Some(("a", "typeof:x.Rows.Select().#item".to_owned())),
            ),
            (
                "foreach (var a in x + y) {}",
                Some(("a", facts::PATTERN_BINDING.to_owned())),
            ),
            (
                "var a = x.Rows[0];",
                Some(("a", "typeof:x.Rows.#item".to_owned())),
            ),
            ("var a = x.Load()[0];", None),
            (
                "Row[] rows; var a = rows[i + 1];",
                Some(("a", "Row".to_owned())),
            ),
            (
                "s.Add(1, a => a.Go());",
                Some(("a", format!("{chain}s,Add,#arg1x0"))),
            ),
            (
                "s.Get<T>(1)?.Add(async (a) => { a.Go(); });",
                Some(("a", format!("{chain}s,Get(),Add,#arg0x0"))),
            ),
            (
                "Func<Row, int> f = a => 1;",
                Some((
                    "a",
                    format!("{}=Func<Row, int>,#arg0x0", facts::CHAIN_QUALIFIER_PREFIX),
                )),
            ),
            ("if (x) a => 1", None),
        ] {
            let found = types(code);
            let expected = expected.map(|(name, kind)| (name.to_owned(), kind));
            assert_eq!(found.first().cloned(), expected, "{code}");
        }
    }

    #[test]
    fn lambdas_of_one_line_have_their_own_parameters() {
        let found = types("s.Add(a => a.Go()); s.Get(a => a.Go());");
        let chain = facts::CHAIN_QUALIFIER_PREFIX;
        let of = |call: &str| ("a".to_owned(), format!("{chain}s,{call},#arg0x0"));
        assert_eq!(found, [of("Add"), of("Get")]);
    }

    #[test]
    fn cut_code_ends() {
        let code = "class A { void M() { var a = s.Get<T>(x => { foreach (var b in rows) { (c, d) => e; } }).F as G; } }";
        for end in 0..code.len() {
            types(&code[..end]);
            types(&code[end..]);
        }
    }
}
