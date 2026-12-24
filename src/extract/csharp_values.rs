//! Types of C# names that no declaration states: `var x = (Row)y`, `var x = store.Open()`,
//! `foreach (var x in rows)` and the parameters of a lambda. One pass over the tokens of a file.

use super::constant_reads::Scopes;
use super::engine::{Spans, type_name};
use super::fast::lexer::{Lexer, Tok, Token};
use crate::domain::dotnet_text::gives_its_type;
use crate::domain::facts::{self, Binding, Facts, RefKind};
use crate::domain::hash::FastMap;

/// What a `(` belongs to while its arguments are read.
struct Open {
    /// The call, `services.AddStore`; nothing for a group or another bracket.
    callee: Option<String>,
    argument: usize,
}

struct Words<'t> {
    text: &'t str,
    tokens: Vec<Token>,
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let tokens: Vec<Token> = Lexer::new(source.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let words = Words {
        text: source,
        tokens,
    };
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
        facts.package = (!package.is_empty()).then_some(package);
    }
    let scopes = Scopes::new(spans);
    let elements = words.elements();
    let mut found: Vec<Binding> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "(" => open.push(Open {
                callee: words.callee(at),
                argument: 0,
            }),
            "[" | "{" => open.push(Open {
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
            "var" if words.at(at + 2) == "=" => {
                if let Some((type_name, declared)) = words.value(at + 3, &elements) {
                    found.push(words.binding(&scopes, at + 1, type_name, declared, None));
                }
            }
            "var" if words.at(at + 2) == "in" => {
                let element = words
                    .collection(at + 3)
                    .and_then(|name| elements.get(name))
                    .copied()
                    .flatten()
                    .map_or_else(|| facts::PATTERN_BINDING.to_owned(), type_name);
                found.push(words.binding(&scopes, at + 1, element, false, None));
            }
            "=" if words.at(at + 1) == ">" && words.joined(at) => {
                if let Some(Open {
                    callee: Some(callee),
                    argument,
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
                }
            }
            _ => {}
        }
    }
    for binding in found {
        let known = facts.bindings.iter_mut().find(|known| {
            known.name == binding.name && known.line == binding.line && known.scope == binding.scope
        });
        match known {
            // The grammar gives `foreach (var x in rows)` the type `var`.
            Some(known) if &*known.type_name == "var" => *known = binding,
            Some(_) => {}
            None => facts.bindings.push(binding),
        }
    }
}

impl<'t> Words<'t> {
    fn at(&self, index: usize) -> &'t str {
        self.tokens.get(index).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    fn is_word(&self, index: usize) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| token.kind == Tok::Word)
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

    /// Whether the next token follows without a space.
    fn joined(&self, index: usize) -> bool {
        matches!(
            (self.tokens.get(index), self.tokens.get(index + 1)),
            (Some(one), Some(next)) if one.end == next.start
        )
    }

    fn binding(
        &self,
        scopes: &Scopes<'_>,
        name: usize,
        type_name: String,
        declared: bool,
        visibility: Option<std::ops::Range<u32>>,
    ) -> Binding {
        let token = &self.tokens[name];
        Binding {
            scope: scopes.at(token.start as usize),
            name: self.at(name).into(),
            type_name: type_name.into(),
            line: token.line,
            visibility,
            value_byte: token.start,
            declared,
        }
    }

    /// Index behind the bracket group that starts at `open`.
    fn behind(&self, open: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for index in open..self.tokens.len() {
            match self.at(index) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Index behind the type arguments that start at `open`; nothing for a comparison.
    fn behind_types(&self, open: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for index in open..self.tokens.len().min(open + 64) {
            match self.at(index) {
                "<" => depth += 1,
                ">" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                "," | "." | "?" | "[" | "]" | "(" | ")" => {}
                _ if self.is_word(index) => {}
                _ => return None,
            }
        }
        None
    }

    /// The only type argument of the group `open..end`.
    fn single(&self, open: usize, end: usize) -> Option<&'t str> {
        let mut depth = 0_i32;
        for index in open + 1..end - 1 {
            match self.at(index) {
                "<" | "(" | "[" => depth += 1,
                ">" | ")" | "]" => depth -= 1,
                "," if depth == 0 => return None,
                _ => {}
            }
        }
        let (first, last) = (self.tokens.get(open)?, self.tokens.get(end - 1)?);
        Some(self.text[first.end as usize..last.start as usize].trim())
    }

    /// The type of the value that starts at `start`, and whether the text states it.
    fn value(
        &self,
        start: usize,
        elements: &FastMap<&str, Option<&str>>,
    ) -> Option<(String, bool)> {
        let start = start + usize::from(self.at(start) == "await");
        if self.at(start) == "(" {
            let end = self.behind(start)?;
            let written =
                &self.text[self.tokens[start].end as usize..self.tokens[end - 1].start as usize];
            let value = self.is_word(end) || self.at(end) == "(";
            return (value && !matches!(self.at(end), "as" | "is" | "switch") && is_type(written))
                .then(|| (type_name(written), true));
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
        if made {
            // `new Row()` alone is a binding of the grammar.
            if !path.contains("().") {
                return None;
            }
            path.insert_str(0, "new ");
        }
        match self.at(index) {
            "as" => {
                let end = (index + 1..self.tokens.len()).find(|&at| self.at(at) == ";")?;
                let written =
                    &self.text[self.tokens[index].end as usize..self.tokens[end].start as usize];
                is_type(written).then(|| (type_name(written), true))
            }
            ";" if stated.is_some() => stated.map(|name| (type_name(name), false)),
            // `rows.First(x => x.Id == id)`
            ";" if let Some((
                collection,
                "First()" | "FirstOrDefault()" | "Single()" | "SingleOrDefault()" | "Last()"
                | "LastOrDefault()" | "Find()" | "ElementAt()",
            )) = path.rsplit_once('.')
                && let Some(Some(element)) =
                    elements.get(collection.rsplit('.').next()?.trim_end_matches("()")) =>
            {
                Some((type_name(element), false))
            }
            ";" if path.ends_with("()") => Some((path, false)),
            ";" if path.contains('.') => Some((format!("{}{path}", facts::TYPEOF_PREFIX), false)),
            _ => None,
        }
    }

    /// The last name of the collection of a `foreach`.
    fn collection(&self, start: usize) -> Option<&'t str> {
        let mut index = start + usize::from(self.at(start) == "await");
        loop {
            if !self.is_word(index) {
                return None;
            }
            let name = self.at(index);
            index += 1;
            if self.at(index) == "(" {
                index = self.behind(index)?;
            }
            match self.at(index) {
                "." => index += 1,
                ")" => return Some(name),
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
                    .and_then(|open| self.single(open, index)),
                "]" if index >= 3 && self.at(index - 2) == "[" && self.is_word(index - 3) => {
                    Some(self.at(index - 3))
                }
                _ => None,
            };
            if let Some(element) = element {
                elements
                    .entry(self.at(index))
                    .and_modify(|known| *known = known.filter(|known| *known == element))
                    .or_insert(Some(element));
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
                name = (name.saturating_sub(64)..name)
                    .rev()
                    .find(|&start| {
                        self.at(start) == "<" && self.behind_types(start) == Some(name + 1)
                    })?
                    .checked_sub(1)?;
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
                if self.at(before) == "new" {
                    return None;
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

    /// Index of the bracket that `close` closes.
    fn before(&self, close: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for index in (0..=close).rev() {
            match self.at(index) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index);
                    }
                }
                _ => {}
            }
        }
        None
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

/// `Row`, `a.Row<Cell>?`, `Row[]`, nothing with an operator or a call.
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
        add(body, &Vec::new(), &mut facts);
        facts
            .bindings
            .iter()
            .map(|binding| (binding.name.to_string(), binding.type_name.to_string()))
            .collect()
    }

    #[test]
    fn values_tell_the_type_of_a_name() {
        let chain = facts::CHAIN_QUALIFIER_PREFIX;
        for (code, expected) in [
            ("var a = (Row)b;", Some(("a", "Row".to_owned()))),
            ("var a = b.c as Row<Cell>;", Some(("a", "Row".to_owned()))),
            (
                "var a = p.GetRequiredService<IStore>();",
                Some(("a", "IStore".to_owned())),
            ),
            (
                "var a = await s.Open(1, f(2)).Read();",
                Some(("a", "s.Open().Read()".to_owned())),
            ),
            ("var a = s.Rows;", Some(("a", "typeof:s.Rows".to_owned()))),
            (
                "List<Row<A>> rows; var a = x.rows.First(b => b.c);",
                Some(("a", "Row".to_owned())),
            ),
            ("var a = b + c;", None),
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
                Some(("a", "Row".to_owned())),
            ),
            (
                "Row[] Load(); foreach (var a in Load()) {}",
                Some(("a", "Row".to_owned())),
            ),
            (
                "List<Row> rows; List<Cell> rows; foreach (var a in rows) {}",
                Some(("a", facts::PATTERN_BINDING.to_owned())),
            ),
            (
                "s.Add(1, a => a.Go());",
                Some(("a", format!("{chain}s,Add,#arg1x0"))),
            ),
            (
                "s.Get<T>(1)?.Add(async (a) => { a.Go(); });",
                Some(("a", format!("{chain}s,Get(),Add,#arg0x0"))),
            ),
            ("Func<Row, int> f = a => 1;", None),
            ("if (x) a => 1", None),
        ] {
            let found = types(code);
            let expected = expected.map(|(name, kind)| (name.to_owned(), kind));
            assert_eq!(found.first().cloned(), expected, "{code}");
        }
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
