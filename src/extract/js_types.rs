//! Types that a JavaScript file states without type syntax: JSDoc of parameters and results, and
//! bodies that only return `this` or a new object. Read from the tokens, once for both
//! extraction paths.

use super::fast::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{self, Binding, Import, Symbol};
use crate::domain::name::Name;

/// The words before `(` that open no parameter list.
const CONTROL: [&str; 8] = [
    "if", "for", "while", "switch", "catch", "with", "await", "return",
];

/// What the `return` statements of a body give back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Returned<'s> {
    Nothing,
    This,
    New(&'s str),
    /// A variable of the body.
    Name(&'s str),
    Unknown,
}

struct Function<'s> {
    /// Tokens of the assigned name and of the function's own name.
    names: [Option<usize>; 2],
    /// Tokens between the parentheses.
    parameters: std::ops::Range<usize>,
    doc: Option<&'s str>,
    returned: Returned<'s>,
    generator: bool,
    /// Byte behind the body.
    end: usize,
}

/// Whether the file may hold what this module reads.
fn applies(path: &str, source: &[u8], words: &[&str]) -> bool {
    matches!(path.rsplit('.').next(), Some("js" | "jsx" | "mjs" | "cjs"))
        && words
            .iter()
            .any(|word| memchr::memmem::find(source, word.as_bytes()).is_some())
}

/// `@typedef {import("./store").Store} Store` is `import type { Store } from "./store"`. A name
/// that the code imports keeps that meaning.
pub(super) fn add_imports(path: &str, source: &[u8], imports: &mut Vec<Import>) {
    if !applies(path, source, &["@typedef"]) {
        return;
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    for (row, line) in text.lines().enumerate() {
        let Some(("typedef", written, rest)) = tag(line) else {
            continue;
        };
        let import = written.trim().strip_prefix("import(").and_then(|rest| {
            let (spec, name) = rest.trim_start().split_once(')')?;
            let spec = spec.trim().trim_matches(['"', '\'']);
            let name = name.trim().strip_prefix('.')?;
            is_path(name).then_some((spec, name))
        });
        let alias = rest.split_whitespace().next().unwrap_or_default();
        let taken = |import: &Import| {
            import.alias.map_or_else(
                || import.names.iter().any(|name| name.as_str() == alias),
                |local| local.as_str() == alias,
            )
        };
        if let Some((spec, name)) = import
            && !name.contains('.')
            && is_path(alias)
            && !imports.iter().any(taken)
        {
            imports.push(Import {
                spec: spec.into(),
                alias: (alias != name).then(|| alias.into()),
                names: vec![name.into()],
                line: u32::try_from(row + 1).unwrap_or(u32::MAX),
                type_only: true,
                ..Import::default()
            });
        }
    }
}

/// Adds the bindings that `path` states in comments and bodies.
pub(super) fn bind(
    path: &str,
    source: &[u8],
    tokens: Option<&[Token]>,
    symbols: &[Symbol],
    scope_of: &dyn Fn(usize) -> Option<u32>,
    bindings: &mut Vec<Binding>,
) {
    if !applies(
        path,
        source,
        &["return this", "return new ", "= new ", "@param", "@return"],
    ) {
        return;
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let lexed: Vec<Token>;
    let tokens = match tokens {
        Some(tokens) => tokens,
        None => {
            lexed = Lexer::new_ts(source).collect();
            &lexed
        }
    };
    let reader = Reader {
        source: text,
        tokens,
    };
    for function in reader.functions() {
        reader.bind(&function, symbols, scope_of, bindings);
    }
}

#[derive(Clone, Copy)]
struct Reader<'s, 't> {
    source: &'s str,
    tokens: &'t [Token],
}

impl<'s> Reader<'s, '_> {
    fn text(&self, at: usize) -> &'s str {
        self.tokens.get(at).map_or("", |token| {
            &self.source[token.start as usize..token.end as usize]
        })
    }

    fn is_comment(&self, at: usize) -> bool {
        matches!(self.tokens[at].kind, Tok::LineComment | Tok::BlockComment)
    }

    /// The code token before `at`.
    fn before(&self, at: usize) -> Option<usize> {
        (0..at).rev().find(|&at| !self.is_comment(at))
    }

    /// The code token behind `at`.
    fn after(&self, at: usize) -> usize {
        (at + 1..self.tokens.len())
            .find(|&at| !self.is_comment(at))
            .unwrap_or(self.tokens.len())
    }

    fn arrow(&self, at: usize) -> bool {
        self.text(at) == "=" && self.text(at + 1) == ">"
    }

    /// The functions of the file, or none where its tokens do not pair up.
    fn functions(self) -> Vec<Function<'s>> {
        let mut functions: Vec<Function<'s>> = Vec::new();
        // Open brackets and the function whose body a brace opens.
        let mut open: Vec<(usize, Option<usize>)> = Vec::new();
        let mut bodies: Vec<usize> = Vec::new();
        // `const store = new Store()` directly in an open body.
        let mut objects: Vec<(usize, &'s str, &'s str)> = Vec::new();
        // Parameters of the function whose body comes next.
        let mut parameters: Option<std::ops::Range<usize>> = None;
        for at in 0..self.tokens.len() {
            if self.tokens[at].bad {
                return Vec::new();
            }
            if self.is_comment(at) {
                continue;
            }
            let text = self.text(at);
            let template = self.tokens[at].kind == Tok::RawStr && text.ends_with("${");
            match text {
                _ if template => open.push((at, None)),
                "(" | "[" => open.push((at, None)),
                "{" => {
                    let body = parameters.take().map(|parameters| {
                        functions.push(self.function(parameters));
                        functions.len() - 1
                    });
                    bodies.extend(body);
                    open.push((at, body));
                }
                ")" | "]" | "}" => {
                    let Some((opener, body)) = open.pop() else {
                        return Vec::new();
                    };
                    if let Some(body) = body {
                        bodies.pop();
                        functions[body].end = self.tokens[at].end as usize;
                        if let Returned::Name(name) = functions[body].returned {
                            functions[body].returned = objects
                                .iter()
                                .find(|object| object.0 == body && object.1 == name)
                                .map_or(Returned::Unknown, |object| Returned::New(object.2));
                        }
                        objects.retain(|object| object.0 != body);
                    }
                    let next = self.after(at);
                    if text == ")" && (self.text(next) == "{" || self.arrow(next)) {
                        let control = self
                            .before(opener)
                            .is_some_and(|at| CONTROL.contains(&self.text(at)));
                        parameters = (!control).then_some(opener + 1..at);
                    }
                    continue;
                }
                "return" => {
                    if let Some(&body) = bodies.last()
                        && self.before(at).is_none_or(|at| self.text(at) != ".")
                    {
                        let returned = self.returned(at);
                        let known = &mut functions[body].returned;
                        if *known == Returned::Nothing {
                            *known = returned;
                        } else if returned != Returned::Nothing && *known != returned {
                            *known = Returned::Unknown;
                        }
                    }
                }
                "const" if let Some(&(_, Some(body))) = open.last() => {
                    let name = self.after(at);
                    let value = self.after(self.after(name));
                    if self.text(self.after(name)) == "="
                        && let Some(class) = self.constructed(value)
                    {
                        objects.push((body, self.text(name), class));
                    }
                }
                _ => {}
            }
            // `(a) => {` and `a => {`: a brace behind an arrow opens a body.
            if self.arrow(at) {
                parameters = Some(parameters.unwrap_or(at..at));
            } else if text != ">" || at == 0 || !self.arrow(at - 1) {
                parameters = None;
            }
        }
        if open.is_empty() {
            functions
        } else {
            Vec::new()
        }
    }

    /// The function whose parameters are these tokens, named by what comes before them.
    fn function(&self, parameters: std::ops::Range<usize>) -> Function<'s> {
        let mut names = [None, None];
        let mut generator = false;
        let mut at = parameters.start.checked_sub(1).and_then(|at| {
            if self.text(at) == "(" {
                self.before(at)
            } else {
                Some(at)
            }
        });
        // `name = function own(` and `name: async (` are reached by `name`.
        if let Some(own) = at.filter(|&at| {
            self.tokens[at].kind == Tok::Word && !matches!(self.text(at), "function" | "async")
        }) {
            names[1] = Some(own);
            at = self.before(own);
        }
        while let Some(word) = at.filter(|&at| matches!(self.text(at), "function" | "async" | "*"))
        {
            generator |= self.text(word) == "*";
            at = self.before(word);
        }
        if let Some(sign) = at.filter(|&at| matches!(self.text(at), "=" | ":")) {
            names[0] = self
                .before(sign)
                .filter(|&at| self.tokens[at].kind == Tok::Word);
        }
        Function {
            names,
            parameters,
            doc: names.iter().flatten().find_map(|&name| self.doc(name)),
            returned: Returned::Nothing,
            generator,
            end: 0,
        }
    }

    /// The JSDoc comment in front of the statement or member that `name` belongs to.
    fn doc(&self, name: usize) -> Option<&'s str> {
        let mut at = name;
        let mut head = true;
        loop {
            let before = at.checked_sub(1)?;
            let token = self.tokens[before];
            let text = self.text(before);
            if token.kind == Tok::BlockComment {
                return (text.starts_with("/**") && text.len() > 4).then_some(text);
            }
            let modifier = matches!(
                text,
                "export"
                    | "default"
                    | "async"
                    | "static"
                    | "get"
                    | "set"
                    | "const"
                    | "let"
                    | "var"
                    | "function"
                    | "*"
                    | "#"
            );
            // `Store.prototype.open = `, `exports.open = `.
            let path = text == "."
                || token.kind == Tok::Word && self.text(at) == "."
                || text == "=" && !head;
            if !modifier && !path {
                return None;
            }
            head = false;
            at = before;
        }
    }

    /// What the `return` at `at` gives back.
    fn returned(&self, at: usize) -> Returned<'s> {
        let value = self.after(at);
        let line = self.tokens[at].line;
        if matches!(self.text(value), ";" | "}")
            || self.tokens.get(value).is_none_or(|token| token.line > line)
        {
            return Returned::Nothing;
        }
        match self.text(value) {
            "null" | "undefined" if self.ends(self.after(value), value) => Returned::Nothing,
            "this" if self.ends(self.after(value), value) => Returned::This,
            "new" => self
                .constructed(value)
                .map_or(Returned::Unknown, Returned::New),
            name if self.tokens[value].kind == Tok::Word && self.ends(self.after(value), value) => {
                Returned::Name(name)
            }
            _ => Returned::Unknown,
        }
    }

    /// Whether the expression up to `last` is over at `at`.
    fn ends(&self, at: usize, last: usize) -> bool {
        matches!(self.text(at), ";" | "}" | "")
            || self.tokens[at].line > self.tokens[last].line && self.tokens[at].kind == Tok::Word
    }

    /// The class of `new Store(..)` or `new api.Store(..)` at `at`, if that is the expression.
    fn constructed(&self, at: usize) -> Option<&'s str> {
        if self.text(at) != "new" {
            return None;
        }
        let first = self.after(at);
        let mut last = first;
        let mut at = self.after(first);
        while self.text(at) == "." {
            last = self.after(at);
            at = self.after(last);
        }
        let class = self
            .source
            .get(self.tokens.get(first)?.start as usize..self.tokens.get(last)?.end as usize)
            .filter(|class| is_path(class))?;
        if self.text(at) == "(" {
            let mut depth = 0_u32;
            while at < self.tokens.len() {
                match self.text(at) {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    _ => {}
                }
                last = at;
                at = self.after(at);
                if depth == 0 {
                    break;
                }
            }
        }
        self.ends(at, last).then_some(class)
    }

    fn bind(
        &self,
        function: &Function<'s>,
        symbols: &[Symbol],
        scope_of: &dyn Fn(usize) -> Option<u32>,
        bindings: &mut Vec<Binding>,
    ) {
        let returned = match function.returned {
            Returned::This => Some("this".into()),
            Returned::New(class) => Some(class.into()),
            Returned::Nothing | Returned::Name(_) | Returned::Unknown => function
                .doc
                .and_then(|doc| tags(doc).find(|tag| tag.0.starts_with("return")))
                .and_then(|(_, written, _)| single_type(written)),
        };
        let declared = function.names.iter().flatten().find_map(|&name| {
            let scope = scope_of(self.tokens[name].start as usize)?;
            let symbol = &symbols[scope as usize];
            let same =
                symbol.name.as_str() == self.text(name) && symbol.line <= self.tokens[name].line;
            same.then_some((scope, symbol))
        });
        if let Some(result) = returned.filter(|_| !function.generator)
            && let Some((scope, symbol)) = declared
            && (result.as_str() != "this" || symbol.kind() == facts::SymKind::Method)
        {
            bindings.push(Binding {
                scope: Some(scope),
                name: String::new().into(),
                type_name: result,
                line: symbol.line,
                visibility: None,
                value_byte: facts::NO_BYTE,
                declared: true,
            });
        }
        let Some(doc) = function.doc else {
            return;
        };
        for (_, written, rest) in tags(doc).filter(|tag| tag.0 == "param") {
            let name = rest.trim_start().trim_start_matches('[');
            let end = name
                .find(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '_' | '$' | '.'))
                .unwrap_or(name.len());
            let Some(type_name) = single_type(written) else {
                continue;
            };
            let Some(at) = self.parameter(function, &name[..end]) else {
                continue;
            };
            let token = self.tokens[at];
            bindings.push(Binding {
                scope: scope_of(token.start as usize),
                name: name[..end].into(),
                type_name,
                line: token.line,
                visibility: u32::try_from(function.end).ok().map(|end| token.start..end),
                value_byte: token.start,
                declared: false,
            });
        }
    }

    /// The plain parameter `name`.
    fn parameter(&self, function: &Function<'_>, name: &str) -> Option<usize> {
        let mut depth = 0_u32;
        for at in function.parameters.clone() {
            match self.text(at) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                text if depth == 0 && text == name => {
                    let before = self.before(at).map_or("", |at| self.text(at));
                    return matches!(before, "(" | ",").then_some(at);
                }
                _ => {}
            }
        }
        None
    }
}

/// The tags of a comment as name, text in braces and rest of the line.
fn tags(doc: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    doc.lines().filter_map(tag)
}

fn tag(line: &str) -> Option<(&str, &str, &str)> {
    let line = line.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '*'));
    let (name, rest) = line.strip_prefix('@')?.split_once('{')?;
    let mut depth = 1_u32;
    let end = rest.find(|ch| {
        depth = match ch {
            '{' => depth + 1,
            '}' => depth - 1,
            _ => depth,
        };
        depth == 0
    })?;
    Some((name.trim_end(), &rest[..end], &rest[end + 1..]))
}

/// `Store` or `api.Store`.
fn is_path(text: &str) -> bool {
    text.split('.').all(|part| {
        part.starts_with(|ch: char| ch.is_alphabetic() || matches!(ch, '_' | '$'))
            && part
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
    })
}

/// The one type with members of its own in a JSDoc type: `?Store`, `(string|Store)`.
fn single_type(written: &str) -> Option<Name> {
    let mut text = written.trim();
    loop {
        let inner = text
            .trim_start_matches(['?', '!'])
            .trim_end_matches(['?', '!', '='])
            .trim();
        let inner = inner
            .strip_prefix("Promise<")
            .and_then(|inner| inner.strip_suffix('>'))
            .or_else(|| {
                let inner = inner.strip_prefix('(')?.strip_suffix(')')?;
                (!inner.contains(['(', ')'])).then_some(inner)
            })
            .unwrap_or(inner);
        if inner == text {
            break;
        }
        text = inner;
    }
    let mut named = text.split('|').map(str::trim).filter(|part| {
        !matches!(
            part.to_ascii_lowercase().as_str(),
            "string"
                | "number"
                | "boolean"
                | "bigint"
                | "symbol"
                | "null"
                | "undefined"
                | "void"
                | "any"
                | "unknown"
                | "never"
                | "*"
                | "object"
                | "function"
                | "array"
                | ""
        )
    });
    let name = named.next()?;
    (is_path(name) && named.all(|other| other == name))
        .then(|| format!("{}{name}", facts::JSDOC_TYPE_PREFIX).into())
}
