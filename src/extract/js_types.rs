//! Types that a JavaScript or TypeScript file states without type syntax: JSDoc of parameters,
//! fields and results, and the values that bodies return, store in a field or give a constant.
//! Read from the tokens, once for both extraction paths.

mod handed;
mod written;

use super::fast::lexer::{Lexer, Tok, Token};
use super::handed::Handed;
use crate::domain::facts::{self, Binding, Import, Ref, RefKind, SymKind, Symbol};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;
use crate::domain::typescript_text;

/// Leaves out the parameters of functions in objects whose type the reader wrote down already.
pub(super) fn drop_known(stated: &mut Vec<Binding>, known: &[Binding]) {
    let expected =
        |binding: &Binding| binding.type_name.contains(facts::STEP_PARAMETER) && binding.declared;
    if !stated.iter().any(expected) {
        return;
    }
    let known: FastSet<(u32, &str)> = known
        .iter()
        .filter(|binding| !binding.type_name.is_empty())
        .map(|binding| (binding.value_byte, binding.name.as_str()))
        .collect();
    stated.retain(|binding| {
        !expected(binding) || !known.contains(&(binding.value_byte, binding.name.as_str()))
    });
}

/// The words before `(` that open no parameter list.
const CONTROL: [&str; 8] = [
    "if", "for", "while", "switch", "catch", "with", "await", "return",
];

/// Words that start no value this module reads.
const NO_VALUE: [&str; 16] = [
    "async",
    "class",
    "delete",
    "false",
    "function",
    "import",
    "null",
    "require",
    "super",
    "switch",
    "true",
    "typeof",
    "undefined",
    "void",
    "yield",
    "return",
];

/// Functions whose argument is the container they list.
const LISTED: [&str; 5] = [
    "Promise.all",
    "Object.values",
    "Object.entries",
    "Object.keys",
    "Array.from",
];

/// Longest recorded value; members of an object behind it are left out.
const LONGEST_VALUE: usize = 320;
/// The assignments of a variable are followed in a block of at most this size.
const LONGEST_LATE_BYTES: usize = 1 << 16;

/// What the `return` statements of a body give back.
#[derive(Clone, PartialEq, Eq)]
enum Returned<'s> {
    Nothing,
    This,
    New(&'s str),
    /// An expression in the form of [`facts::VALUE_PREFIX`].
    Value(String),
    Unknown,
}

/// `const store = new Store()` directly in an open body.
struct Local {
    body: usize,
    /// First token of the value.
    at: usize,
    /// `None` once a block inside the body declares the name again.
    value: Option<String>,
}

/// `const disk = host.disk`: another name for a value.
struct Alias {
    name: usize,
    value: String,
    /// The byte behind the bracket it stands in; zero outside of every bracket.
    end: u32,
}

/// `let disk;`: a variable that gets its values later.
struct Late {
    alias: usize,
    /// Name tokens of its assignments.
    writes: Vec<usize>,
    /// What they assign and the name token before it; `None` once one of them is not known.
    values: Option<Vec<(usize, String)>>,
}

struct Member<'s> {
    name: usize,
    declared: &'s str,
    optional: bool,
}

/// What the tokens of a file declare.
#[derive(Default)]
struct Declared<'s> {
    functions: Vec<Function<'s>>,
    /// Name and value of the constants of the module.
    constants: Vec<(usize, String)>,
    aliases: Vec<Alias>,
    /// Names a loop or an array pattern binds, with their visible bytes.
    parts: Vec<(Alias, u32)>,
    /// Braces of object literals and the types written for them.
    objects: Vec<(usize, &'s str)>,
    /// Name, type and `?` of the members of `type Host = { store?: Store }`.
    members: Vec<Member<'s>>,
    /// Position, name and type of further fields.
    indexed: Vec<written::WrittenField<'s>>,
    calls: Vec<handed::HandedCall>,
    /// The default values of the parameters of a function, by their key.
    defaults: Vec<(u32, Vec<(String, String)>)>,
}

/// What a name means at the place that is read.
#[derive(Default)]
struct Names<'s> {
    /// Open function bodies, outermost first.
    bodies: Vec<usize>,
    /// The locals of open bodies by name, innermost last, and the order they came in.
    locals: FastMap<&'s str, Vec<Local>>,
    order: Vec<(usize, &'s str)>,
    /// Names that a parameter or a declaration inside a bracket binds somewhere in the file.
    inside: FastSet<&'s str>,
    /// The place is outside of every bracket.
    module: bool,
}

impl<'s> Names<'s> {
    fn local(&self, name: &str) -> Option<&Local> {
        self.locals.get(name)?.last()
    }

    /// The value of `name`, written with names of the module only.
    fn value(&self, name: &str) -> Option<String> {
        match self.local(name) {
            Some(local) => local.value.clone(),
            None if !self.module && self.inside.contains(name) => None,
            None => Some(name.to_owned()),
        }
    }

    fn declare(&mut self, name: &'s str, local: Local) {
        self.order.push((local.body, name));
        self.locals.entry(name).or_default().push(local);
    }

    /// A block or function inside the body declares `name` for itself.
    fn hide(&mut self, name: &'s str) {
        if let Some(local) = self
            .locals
            .get_mut(name)
            .and_then(|locals| locals.last_mut())
        {
            local.value = None;
        }
        self.inside.insert(name);
    }

    fn close(&mut self, body: usize) {
        self.bodies.pop();
        while let Some(&(_, name)) = self.order.last().filter(|last| last.0 == body) {
            self.order.pop();
            if let Some(locals) = self.locals.get_mut(name) {
                locals.pop();
            }
        }
    }
}

struct Function<'s> {
    /// Tokens of the assigned name and of the function's own name.
    names: [Option<usize>; 2],
    /// Tokens between the parentheses.
    parameters: std::ops::Range<usize>,
    doc: Option<&'s str>,
    returned: Returned<'s>,
    /// `this.field = value` as token of the field, class or variable and whether it is a class.
    fields: Vec<(usize, &'s str, bool)>,
    /// `this.field = options.store` as token of the field and what starts with a parameter.
    given: Vec<(usize, String)>,
    generator: bool,
    /// Its declared result.
    declared: Option<&'s str>,
    /// Byte behind the body; zero for an expression.
    end: usize,
}

fn member_type(member: &Member<'_>) -> String {
    field_type(member.declared, member.optional)
}

fn field_type(declared: &str, optional: bool) -> String {
    #[cfg(feature = "lang-typescript")]
    return super::lang::typescript::field_type(declared, optional);
    #[cfg(not(feature = "lang-typescript"))]
    {
        let _ = optional;
        declared.to_owned()
    }
}

/// A written type as a constant of the module keeps it.
fn module_type(declared: &str) -> Option<String> {
    #[cfg(feature = "lang-typescript")]
    return typescript_text::kept_type(declared).or_else(|| {
        let name = typescript_text::plain_name(declared)?;
        Some(format!("{}{name}", facts::FULL_TYPE_PREFIX))
    });
    #[cfg(not(feature = "lang-typescript"))]
    {
        let _ = declared;
        None
    }
}

/// Whether a pattern inside a pattern takes `taken` out of `value`.
fn is_nested(taken: &str, value: &str) -> bool {
    taken[value.len()..].matches('.').count() > 1
}

/// Whether the file may hold what this module reads.
pub(super) fn is_javascript(path: &str) -> bool {
    matches!(path.rsplit('.').next(), Some("js" | "jsx" | "mjs" | "cjs"))
}

fn holds(source: &[u8], words: &[&str]) -> bool {
    words
        .iter()
        .any(|word| memchr::memmem::find(source, word.as_bytes()).is_some())
}

/// `@typedef {import("./store").Store} Store` is `import type { Store } from "./store"`. A name
/// that the code imports keeps that meaning.
pub(super) fn add_imports(path: &str, source: &[u8], imports: &mut Vec<Import>) {
    if !is_javascript(path) || !holds(source, &["@typedef"]) {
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

/// What comments and bodies state.
#[derive(Default)]
pub(super) struct Stated {
    pub bindings: Vec<Binding>,
    /// Position, name and type of a field of the enclosing class.
    pub fields: Vec<(usize, String, String)>,
    /// `util.inherits(Truck, Car)`, assignments of a prototype and members read as values.
    pub refs: Vec<Ref>,
    /// Parameters without a type and what calls hand over.
    pub handed: Handed,
}

/// The function that `this` of a field outside a class belongs to: `function Store() {}` for its
/// body and for `Store.prototype.open`.
pub(super) fn constructor(symbols: &[Symbol], mut scope: u32) -> Option<u32> {
    while let Some(parent) = symbols[scope as usize].parent {
        scope = parent;
    }
    let symbol = &symbols[scope as usize];
    if symbol.owner.is_empty() {
        return (symbol.kind() == SymKind::Fn).then_some(scope);
    }
    top_level(symbols, &symbol.owner).filter(|&id| symbols[id as usize].kind() == SymKind::Fn)
}

/// The function or class `name` of the file.
fn top_level(symbols: &[Symbol], name: &str) -> Option<u32> {
    symbols
        .iter()
        .position(|symbol| {
            symbol.parent.is_none()
                && *symbol.name == *name
                && matches!(symbol.kind(), SymKind::Fn | SymKind::Class)
        })
        .and_then(|index| u32::try_from(index).ok())
}

/// Reads the types that `path` states in comments and bodies, and the routes it names.
pub(super) fn read(
    path: &str,
    source: &[u8],
    tokens: Option<&[Token]>,
    symbols: &[Symbol],
    scope_of: &dyn Fn(usize) -> Option<u32>,
) -> Stated {
    let text = std::str::from_utf8(source).unwrap_or_default();
    let names_path = (is_javascript(path) || super::bindings::javascript(path))
        && super::route_uses::names_path(text);
    let lexed: Vec<Token>;
    let tokens = match tokens {
        None if names_path => {
            lexed = Lexer::new_ts(source).collect();
            Some(lexed.as_slice())
        }
        tokens => tokens,
    };
    let mut stated = types(path, source, tokens, symbols, scope_of);
    if names_path && let Some(tokens) = tokens {
        let scope_of = |token: &Token| scope_of(token.start as usize);
        let uses = super::route_uses::find(text, tokens, &scope_of);
        stated.refs.extend(uses);
    }
    stated
}

fn types(
    path: &str,
    source: &[u8],
    tokens: Option<&[Token]>,
    symbols: &[Symbol],
    scope_of: &dyn Fn(usize) -> Option<u32>,
) -> Stated {
    let mut stated = Stated::default();
    let typed = super::bindings::javascript(path) && !is_javascript(path);
    if !typed
        && (!is_javascript(path)
            || !holds(
                source,
                &[
                    "return ",
                    "=> ",
                    "= new ",
                    "@param",
                    "@return",
                    "@type",
                    "prototype",
                    "inherits",
                    ".bind(",
                    ".call(",
                    ".apply(",
                    "typeof ",
                    "instanceof",
                    "new ",
                    "=>",
                    "function",
                ],
            ))
    {
        return stated;
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return stated;
    };
    let lexed: Vec<Token>;
    let tokens = match tokens {
        Some(tokens) => tokens,
        None => {
            lexed = Lexer::new_ts(source).collect();
            &lexed
        }
    };
    let mates = mates(text, tokens);
    let reader = Reader {
        mates: &mates,
        source: text,
        tokens,
        typed,
    };
    let guards = super::narrowing::guards(&reader).into_iter();
    stated.bindings.extend(guards.filter_map(|guard| {
        let scope = scope_of(guard.position);
        guard.binding(source, scope)
    }));
    let owner = |function: &Function<'_>| reader.symbol(function, symbols, scope_of);
    let declared = reader.declarations(&owner);
    reader.literal_members(&declared.objects, symbols, scope_of, &mut stated.refs);
    reader.member_reads(scope_of, &mut stated.refs);
    for function in &declared.functions {
        reader.state(function, symbols, scope_of, &mut stated);
    }
    for (name, value) in declared.constants {
        reader.constant(name, &value, symbols, &mut stated.bindings);
    }
    for alias in declared.aliases {
        let token = reader.tokens[alias.name];
        stated.bindings.push(Binding {
            scope: scope_of(token.start as usize),
            name: reader.text(alias.name).into(),
            type_name: format!("{}{}", facts::TYPEOF_PREFIX, alias.value).into(),
            line: token.line,
            visibility: (alias.end > 0).then_some(token.start..alias.end),
            value_byte: token.start,
            declared: true,
        });
    }
    for (part, start) in declared.parts {
        let token = reader.tokens[part.name];
        stated.bindings.push(Binding {
            scope: scope_of(token.start as usize),
            name: reader.text(part.name).into(),
            type_name: match part.value.starts_with(facts::CHAIN_QUALIFIER_PREFIX) {
                true => part.value.into(),
                false => format!("{}{}", facts::TYPEOF_PREFIX, part.value).into(),
            },
            line: token.line,
            visibility: Some(start..part.end),
            value_byte: token.start,
            declared: true,
        });
    }
    stated.fields.extend(declared.members.iter().map(|member| {
        (
            reader.tokens[member.name].start as usize,
            reader.text(member.name).to_owned(),
            member_type(member),
        )
    }));
    let indexed = declared.indexed.into_iter();
    stated.fields.extend(indexed.map(|(position, name, value)| {
        let type_name = match name {
            facts::INDEX_SIGNATURE => format!("{}{value}", facts::FULL_TYPE_PREFIX),
            _ => value,
        };
        (position, name.to_owned(), type_name)
    }));
    let parameters = declared.functions.iter().map(|it| it.parameters.clone());
    let bound: FastSet<usize> = parameters
        .flat_map(|range| reader.taken(range).into_iter().map(|it| it.at))
        .collect();
    for function in &declared.functions {
        if let Some(scope) = owner(function) {
            reader.hands(
                function,
                scope,
                &bound,
                &mut stated.handed,
                &mut stated.refs,
            );
        }
    }
    for call in &declared.calls {
        reader.gives(call, scope_of, &mut stated.handed);
    }
    for (scope, given) in &declared.defaults {
        let receiver = handed::own_defaults(*scope);
        stated.handed.gives(Some(*scope), &receiver, "=", given);
    }
    if typed {
        return stated;
    }
    reader.documented_fields(&mut stated.fields);
    reader.inherits(symbols, &mut stated.refs);
    stated
}

#[derive(Clone, Copy)]
pub(super) struct Reader<'s, 't> {
    pub(super) source: &'s str,
    pub(super) tokens: &'t [Token],
    /// The bracket that closes each open one, found once: `describe(.., () => { .. })` holds a
    /// whole file and would be passed over by every call around a place. `UNCLOSED` without one.
    mates: &'t [u32],
    /// TypeScript: declared types win and comments state none.
    pub(super) typed: bool,
}

const UNCLOSED: u32 = u32::MAX;

fn mates(text: &str, tokens: &[Token]) -> Vec<u32> {
    let mut mates = vec![UNCLOSED; tokens.len()];
    let mut open: Vec<usize> = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        let (start, end) = (token.start as usize, token.end as usize);
        match token.kind {
            Tok::RawStr
                if text
                    .get(start..end)
                    .is_some_and(|text| text.ends_with("${")) =>
            {
                open.push(at);
            }
            Tok::Punct => match text.as_bytes().get(start) {
                Some(b'(' | b'[' | b'{') => open.push(at),
                Some(b')' | b']' | b'}') => {
                    if let Some(start) = open.pop() {
                        mates[start] = u32::try_from(at).unwrap_or(UNCLOSED);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    mates
}

impl<'s> Reader<'s, '_> {
    pub(super) fn text(&self, at: usize) -> &'s str {
        // A token that the end of the file cuts off has no text.
        self.tokens
            .get(at)
            .and_then(|token| self.source.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    fn is_comment(&self, at: usize) -> bool {
        matches!(self.tokens[at].kind, Tok::LineComment | Tok::BlockComment)
    }

    /// The code token before `at`.
    pub(super) fn before(&self, at: usize) -> Option<usize> {
        (0..at).rev().find(|&at| !self.is_comment(at))
    }

    /// The code token behind `at`.
    pub(super) fn after(&self, at: usize) -> usize {
        (at + 1..self.tokens.len())
            .find(|&at| !self.is_comment(at))
            .unwrap_or(self.tokens.len())
    }

    fn arrow(&self, at: usize) -> bool {
        self.text(at) == "=" && self.text(at + 1) == ">"
    }

    /// What the file declares, or nothing where its tokens do not pair up.
    fn declarations(&self, owner: &dyn Fn(&Function<'s>) -> Option<u32>) -> Declared<'s> {
        let mut functions: Vec<Function<'s>> = Vec::new();
        let mut constants = Vec::new();
        let mut aliases: Vec<Alias> = Vec::new();
        let mut parts: Vec<(Alias, u32)> = Vec::new();
        let mut objects: Vec<(usize, &'s str)> = Vec::new();
        let mut members: Vec<Member<'s>> = Vec::new();
        let mut late: Vec<Late> = Vec::new();
        // The late variables by name, innermost last.
        let mut late_names: FastMap<&str, Vec<usize>> = FastMap::default();
        let mut indexed = Vec::new();
        let mut calls = Vec::new();
        let mut defaults = Vec::new();
        // Tokens of the parameters with the name of a late variable.
        let mut bound: Vec<usize> = Vec::new();
        // The open bracket each of them stands in, innermost last.
        let mut inside: Vec<(usize, usize)> = Vec::new();
        // Open brackets and the function whose body a brace opens.
        let mut open: Vec<(usize, Option<usize>)> = Vec::new();
        let mut names = Names::default();
        // Parameters of the function whose body comes next.
        let mut parameters: Option<std::ops::Range<usize>> = None;
        // The brace behind a declared result: `(): Store {`.
        let mut annotated: Option<usize> = None;
        // `(` of the function in `const build: Handler = (host) => ..` and the type before it.
        let mut expected: Option<(usize, &str)> = None;
        for at in 0..self.tokens.len() {
            if self.tokens[at].bad {
                return Default::default();
            }
            let token = &self.tokens[at];
            let first = self.source.as_bytes().get(token.start as usize);
            let counts = match token.kind {
                Tok::LineComment | Tok::BlockComment => continue,
                Tok::Word => {
                    token.end - token.start > 2
                        && matches!(first, Some(b'r' | b'c' | b't' | b'l' | b'v' | b'f' | b'i'))
                }
                Tok::Punct => matches!(
                    first,
                    Some(b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'=' | b'>')
                ),
                Tok::RawStr => true,
                _ => false,
            };
            if !counts {
                if annotated.is_none() {
                    parameters = None;
                }
                continue;
            }
            let text = self.text(at);
            let template = self.tokens[at].kind == Tok::RawStr && text.ends_with("${");
            match text {
                _ if template => open.push((at, None)),
                "(" | "[" => {
                    if text == "(" {
                        calls.extend(self.handed_call(at, &names));
                    }
                    open.push((at, None));
                }
                "{" => {
                    let body = parameters
                        .take_if(|_| annotated.is_none_or(|body| body == at))
                        .map(|parameters| {
                            let result = annotated
                                .take()
                                .and_then(|_| self.declared_result(parameters.end, at));
                            let mut function = self.function(parameters);
                            function.declared = result;
                            functions.push(function);
                            functions.len() - 1
                        });
                    if let Some(body) = body.filter(|_| !self.typed)
                        && let Some(scope) = owner(&functions[body])
                    {
                        let given = self.defaults(functions[body].parameters.clone(), &names);
                        if !given.is_empty() {
                            defaults.push((scope, given));
                        }
                        // What the calls of the function hand over.
                        for it in self.taken(functions[body].parameters.clone()) {
                            let value = format!("{}{scope}:{}", facts::HANDED_PREFIX, it.name);
                            let (at, value) = (it.at, Some(value));
                            names.declare(it.name, Local { body, at, value });
                        }
                    }
                    names.bodies.extend(body);
                    open.push((at, body));
                }
                ")" | "]" | "}" => {
                    let Some((opener, body)) = open.pop() else {
                        return Default::default();
                    };
                    while let Some(&(_, alias)) = inside.last().filter(|last| last.0 == opener) {
                        aliases[alias].end = self.tokens[at].end;
                        inside.pop();
                    }
                    if self.typed && text == "}" {
                        objects.extend(self.judged(opener, at));
                    }
                    if let Some(body) = body {
                        functions[body].end = self.tokens[at].end as usize;
                        names.close(body);
                    }
                    let next = self.after(at);
                    if text == ")" && annotated.is_none() {
                        let declared = (self.typed && self.text(next) == ":")
                            .then(|| self.declared_body(next))
                            .flatten();
                        if self.text(next) == "{" || self.arrow(next) || declared.is_some() {
                            let control = self
                                .before(opener)
                                .is_some_and(|at| CONTROL.contains(&self.text(at)));
                            parameters = (!control).then_some(opener + 1..at);
                            annotated = declared.filter(|_| !control);
                            if !control {
                                self.bind(opener + 1..at, &mut names);
                                if !late.is_empty() {
                                    let names = opener + 1..at;
                                    bound.extend(
                                        names.filter(|&at| late_names.contains_key(self.text(at))),
                                    );
                                }
                                parts.extend(self.nested_parameters(opener, at, declared));
                                if self.typed {
                                    let (names, own) = self.default_values(opener, at);
                                    parts.extend(self.seen_inside(names, at, declared));
                                    indexed.extend(own);
                                }
                                if let Some((_, of)) = expected.take_if(|it| it.0 == opener) {
                                    let names = self.expected_parameters(opener, at, of);
                                    parts.extend(self.seen_inside(names, at, declared));
                                } else if self.typed && self.after(opener) < at {
                                    let around: Vec<usize> =
                                        open.iter().rev().take(8).rev().map(|it| it.0).collect();
                                    let names =
                                        self.member_parameters(&around, &objects, opener, at);
                                    let names = names.unwrap_or_default();
                                    parts.extend(self.seen_inside(names, at, declared));
                                }
                            }
                        }
                    }
                    if annotated.is_none()
                        && self.arrow(next)
                        && let Some(parameters) = &parameters
                        && let Some(returned) = self.arrow_returned(next, &names)
                    {
                        functions.push(Function {
                            returned,
                            ..self.function(parameters.clone())
                        });
                    }
                    continue;
                }
                "for" if self.typed && self.before(at).is_none_or(|at| self.text(at) != ".") => {
                    parts.extend(self.loop_parts(at).unwrap_or_default());
                }
                "type" if self.typed => members.extend(self.alias_members(at)),
                "return" => {
                    if let Some(&body) = names.bodies.last()
                        && self.before(at).is_none_or(|at| self.text(at) != ".")
                    {
                        let value = self.after(at);
                        if self.text(value) == "{"
                            && let Some(declared) = functions[body].declared
                        {
                            objects.push((value, declared));
                        }
                        let returned = self.returned(at, &names);
                        let known = &mut functions[body].returned;
                        if *known == Returned::Nothing {
                            *known = returned;
                        } else if returned != Returned::Nothing && *known != returned {
                            *known = Returned::Unknown;
                        }
                    }
                }
                "this" if self.text(at + 1) == "." && self.text(at + 3) == "=" => {
                    let value = self.after(at + 3);
                    if let Some(&body) = names.bodies.last()
                        && !self.typed
                        && let Some(given) = self.value(value, &names)
                        && given.starts_with(facts::HANDED_PREFIX)
                    {
                        functions[body].given.push((at + 2, given));
                    }
                    // `this.log = options.log || new Log()`
                    if let Some(&body) = names.bodies.last()
                        && !self.typed
                        && let Some((text, _)) = self.written_alternatives(value)
                        && let Some((_, last)) = text.rsplit_once(" || ")
                        && let Some(class) = last
                            .strip_prefix("(_ as ")
                            .and_then(|class| class.strip_suffix(')'))
                    {
                        // The option may be another one, so this is no more than a comment says.
                        let class = format!("{}{class}", facts::JSDOC_TYPE_PREFIX);
                        functions[body].given.push((at + 2, class));
                    }
                    let named = self
                        .tokens
                        .get(value)
                        .is_some_and(|it| it.kind == Tok::Word);
                    if let Some(&body) = names.bodies.last()
                        && named
                        && self.ends(self.after(value), value)
                    {
                        let word = self.text(value);
                        let class = names
                            .local(word)
                            .filter(|local| local.body == body && local.value.is_some())
                            .and_then(|local| self.constructed(local.at));
                        let field = (at + 2, class.unwrap_or(word), class.is_some());
                        functions[body].fields.push(field);
                    }
                }
                "const" | "let" | "var" | "function" | "class"
                    if self.before(at).is_none_or(|at| self.text(at) != ".") =>
                {
                    if self.typed && text == "class" {
                        indexed.extend(self.field_values(at).unwrap_or_default());
                        indexed.extend(self.computed_members(at).unwrap_or_default());
                    }
                    if self.typed
                        && let colon = self.after(self.after(at))
                        && self.text(colon) == ":"
                        && let Some((declared, sign)) = self.written_type(self.after(colon))
                        && self.text(sign) == "="
                    {
                        let mut value = self.after(sign);
                        if self.text(value) == "async" {
                            value = self.after(value);
                        }
                        match self.text(value) {
                            "{" => objects.push((value, declared)),
                            "(" => expected = Some((value, declared)),
                            _ => {}
                        }
                    }
                    let later = self.typed && matches!(text, "let" | "var");
                    if later && self.starts_empty(at) {
                        inside.extend(open.last().map(|open| (open.0, aliases.len())));
                        let name = self.text(self.after(at));
                        late_names.entry(name).or_default().push(late.len());
                        late.push(Late {
                            alias: aliases.len(),
                            writes: Vec::new(),
                            values: Some(Vec::new()),
                        });
                        aliases.push(Alias {
                            name: self.after(at),
                            value: String::new(),
                            end: 0,
                        });
                    } else if matches!(text, "const" | "let" | "var") {
                        let fixed = text == "const" || later || self.is_self(at);
                        let named = match self.alias(at).filter(|_| fixed) {
                            Some((name, value)) => vec![(name, value.to_owned())],
                            None if self.typed => self.taken_out(at, !open.is_empty()),
                            None => self.either(at),
                        };
                        for (name, value) in named {
                            inside.extend(open.last().map(|open| (open.0, aliases.len())));
                            aliases.push(Alias {
                                name,
                                value,
                                end: 0,
                            });
                        }
                    }
                    names.module = open.is_empty();
                    // `declare let host: Host` keeps its type whatever is assigned.
                    let ambient = self.before(at).is_some_and(|at| self.text(at) == "declare");
                    let constant = (text == "const" || ambient && matches!(text, "let" | "var"))
                        .then(|| self.constant_value(at, &names))
                        .flatten();
                    names.module = false;
                    match (open.last(), constant) {
                        (None, Some((name, _, value))) => constants.push((name, value)),
                        (Some(&(_, Some(body))), Some((name, at, value))) => {
                            let name = self.text(name);
                            let value = Some(value);
                            names.declare(name, Local { body, at, value });
                        }
                        (None, None) => {}
                        (Some(_), _) => {
                            for name in self.words(self.declared(at)) {
                                names.hide(name);
                            }
                        }
                    }
                }
                "interface" if self.typed => {
                    indexed.extend(self.index_signature(at).map(|(position, value)| {
                        (position, facts::INDEX_SIGNATURE, value.to_owned())
                    }));
                    indexed.extend(self.construct_signature(at));
                    indexed.extend(self.call_signatures(at).unwrap_or_default());
                    indexed.extend(self.computed_members(at).unwrap_or_default());
                }
                "=" if self.typed && self.arrow(at) => {
                    // `rows[0].map(row => row.next())`
                    if let Some(name) = self.before(at)
                        && self.tokens[name].kind == Tok::Word
                        && let Some(call) = self.before(name)
                        && let Some(found) = self
                            .visited_pattern(name, call)
                            .or_else(|| self.constructor_callback(call, name + 1, call))
                    {
                        parts.extend(self.seen_inside(found, name, None));
                    }
                }
                "=" if !late.is_empty() => {
                    let named = self.assigned(at).and_then(|name| {
                        let named = late_names.get_mut(self.text(name))?;
                        // Variables of closed blocks are over.
                        while aliases[late[*named.last()?].alias].end > 0 {
                            named.pop();
                        }
                        Some((name, *named.last()?))
                    });
                    if let Some((name, found)) = named {
                        let late = &mut late[found];
                        late.writes.push(name);
                        let value = self
                            .written_operand(self.after(at))
                            .filter(|(_, last)| self.ends(self.after(*last), *last))
                            .map(|(value, _)| value);
                        match (value, &mut late.values) {
                            (Some(value), Some(values)) => {
                                values.extend(value.into_iter().map(|value| (name, value)));
                            }
                            (None, values) => *values = None,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            // `(a) => {` and `a => {`: a brace behind an arrow opens a body.
            if self.arrow(at) {
                let own = at - usize::from(at > 0)..at;
                if parameters.is_none() && at > 0 {
                    names.hide(self.text(at - 1));
                    if late_names.contains_key(self.text(at - 1)) {
                        bound.push(at - 1);
                    }
                    if let Some(returned) = self.arrow_returned(at, &names) {
                        functions.push(Function {
                            returned,
                            ..self.function(own.clone())
                        });
                    }
                }
                parameters = Some(parameters.unwrap_or(own));
            } else if annotated.is_none() && (text != ">" || at == 0 || !self.arrow(at - 1)) {
                parameters = None;
            }
        }
        bound.sort_unstable();
        for late in late {
            let value = self.late_value(&aliases[late.alias], &late, &bound);
            aliases[late.alias].value = value.unwrap_or_default();
        }
        aliases.retain(|alias| !alias.value.is_empty());
        if open.is_empty() {
            Declared {
                functions,
                constants,
                aliases,
                parts,
                objects,
                members,
                indexed,
                calls,
                defaults,
            }
        } else {
            Default::default()
        }
    }

    /// Position and value type of `interface Stores<T> { [name: string]: T }`, whose only member
    /// is an index signature.
    fn index_signature(&self, keyword: usize) -> Option<(usize, &'s str)> {
        let mut at = self.after(keyword);
        while self.text(at) != "{" {
            if matches!(self.text(at), "" | ";" | "=" | "}" | ")" | "extends") {
                return None;
            }
            at = self.after(at);
        }
        let end = self.closing(at)?;
        let mut open = self.after(at);
        if self.text(open) == "readonly" {
            open = self.after(open);
        }
        let key = self.after(open);
        if self.text(open) != "[" || self.text(self.after(key)) != ":" {
            return None;
        }
        let colon = self.after(self.closing(open)?);
        let (value, last) = self.written_type(self.after(colon))?;
        let last = if matches!(self.text(last), ";" | ",") {
            self.after(last)
        } else {
            last
        };
        (self.text(colon) == ":" && last == end).then(|| (self.tokens[open].start as usize, value))
    }

    /// `let disk;`, `let disk = null`: no type and no value yet.
    fn starts_empty(&self, keyword: usize) -> bool {
        let name = self.after(keyword);
        let sign = self.after(name);
        self.tokens.get(name).is_some_and(|it| it.kind == Tok::Word)
            && (self.ends(sign, name)
                || self.text(sign) == "=" && {
                    let value = self.after(sign);
                    matches!(self.text(value), "null" | "undefined")
                        && self.ends(self.after(value), value)
                })
    }

    /// The name that `disk = ..` or `disk ??= ..` at the sign `at` assigns.
    fn assigned(&self, at: usize) -> Option<usize> {
        if matches!(self.text(at + 1), "=" | ">") {
            return None;
        }
        let mut name = self.before(at)?;
        if matches!(self.text(name), "?" | "|" | "&") && self.text(name - 1) == self.text(name) {
            name = self.before(name - 1)?;
        }
        let free = self.before(name).is_none_or(|before| {
            !matches!(self.text(before), "." | "#" | "let" | "const" | "var" | ":")
        });
        (free && self.tokens[name].kind == Tok::Word).then_some(name)
    }

    /// Everything that a variable without a first value is assigned, as `a || b`.
    fn late_value(&self, alias: &Alias, late: &Late, bound: &[usize]) -> Option<String> {
        let name = self.text(alias.name);
        let start = self.tokens[alias.name].end as usize;
        let end = match alias.end {
            0 => self.source.len(),
            end => end as usize,
        };
        if end - start > LONGEST_LATE_BYTES {
            return None;
        }
        let from = bound.partition_point(|&at| (self.tokens[at].start as usize) < start);
        let hidden = bound[from..]
            .iter()
            .take_while(|&&at| (self.tokens[at].start as usize) < end)
            .any(|&at| self.text(at) == name);
        let mut values: Vec<(usize, &String)> = Vec::new();
        for (write, value) in late.values.as_ref().filter(|_| !hidden)? {
            // `node = node.next()` leads to no type of its own.
            let own = value
                .strip_prefix(name)
                .is_some_and(|rest| rest.starts_with(['.', '[']));
            // The same text can mean another value elsewhere, except behind `new`.
            let known = value.starts_with("new ") && values.iter().any(|(_, it)| *it == value);
            if !own && !known {
                values.push((*write, value));
            }
        }
        // A loop, a pattern or a declaration of the name writes it as well.
        let mut from = start;
        while let Some(at) = self
            .source
            .as_bytes()
            .get(from..end)
            .and_then(|text| super::narrowing::first_write(text, name.as_bytes()))
        {
            let at = from + at;
            late.writes
                .binary_search_by_key(&at, |&write| self.tokens[write].start as usize)
                .ok()?;
            from = at + name.len();
        }
        let values: Vec<String> = values
            .into_iter()
            .map(|(write, value)| {
                let token = &self.tokens[write];
                let prefix = facts::ASSIGNED_PREFIX;
                format!("{prefix}{}.{} {value}", token.start, token.line)
            })
            .collect();
        let text = values.join(" || ");
        (text.len() <= LONGEST_VALUE).then_some(text)
    }

    /// `Promise<Store>` of `(): Promise<Store> => {` between the parameters' end and the brace.
    fn declared_result(&self, close: usize, brace: usize) -> Option<&'s str> {
        let first = self.after(self.after(close));
        let mut last = self.before(brace)?;
        if self.text(last) == ">" && self.text(last - 1) == "=" {
            last = self.before(last - 1)?;
        }
        self.span(first, last)
    }

    /// The members of the object types that `type Host = { store: Store } & Base` writes out. A
    /// name with two types belongs to none.
    fn alias_members(&self, keyword: usize) -> Vec<Member<'s>> {
        let mut members: Vec<Member<'s>> = Vec::new();
        let name = self.after(keyword);
        let mut at = self.after(name);
        let mut angles = 0_usize;
        while angles > 0 || self.text(at) == "<" {
            match self.text(at) {
                "<" => angles += 1,
                ">" if self.text(at - 1) != "=" => angles -= 1,
                "(" | "[" | "{" => at = self.closing(at).unwrap_or(self.tokens.len()),
                "" | ";" => return members,
                _ => {}
            }
            at = self.after(at);
        }
        if self.text(at) != "=" || self.tokens[name].kind != Tok::Word {
            return members;
        }
        let mut part = self.after(at);
        while matches!(self.text(part), "|" | "&") {
            part = self.after(part);
        }
        while let Some((_, end)) = self.written_part(part) {
            let last = self.before(end).unwrap_or(part);
            if self.text(part) == "{" && self.closing(part) == Some(last) {
                self.object_members(part, last, &mut members);
            }
            if !matches!(self.text(end), "|" | "&") {
                break;
            }
            part = self.after(end);
        }
        // The one type of each name, taken by its first member.
        let mut types: FastMap<&str, Option<&str>> = FastMap::default();
        for member in &members {
            types
                .entry(self.text(member.name))
                .and_modify(|known| *known = known.filter(|known| *known == member.declared))
                .or_insert(Some(member.declared));
        }
        members.retain(|member| {
            types
                .get_mut(self.text(member.name))
                .and_then(Option::take)
                .is_some()
        });
        members
    }

    /// One part of `A | B` or `A & B` from `first` on and the token behind it.
    fn written_part(&self, first: usize) -> Option<(usize, usize)> {
        let mut angles = 0_usize;
        let mut last = first;
        let mut at = first;
        loop {
            match self.text(at) {
                "" if at > first => break,
                "" => return None,
                "=" if self.text(at + 1) == ">" => at += 1,
                "|" | "&" | "," | ")" | "]" | "}" | "=" | ";" if angles == 0 => break,
                "<" => angles += 1,
                ">" => angles = angles.checked_sub(1)?,
                "(" | "[" | "{" => at = self.closing(at)?,
                _ => {}
            }
            last = at;
            at = self.after(at);
            if angles == 0 && self.ends(at, last) {
                break;
            }
        }
        (at > first).then_some((last, at))
    }

    /// The typed members between the braces of an object type.
    fn object_members(&self, open: usize, close: usize, members: &mut Vec<Member<'s>>) {
        let mut at = self.after(open);
        while at < close {
            if self.text(at) == "readonly" && !matches!(self.text(self.after(at)), ":" | "?") {
                at = self.after(at);
            }
            let name = at;
            let mut sign = self.after(name);
            let optional = self.text(sign) == "?";
            if optional {
                sign = self.after(sign);
            }
            at = sign;
            if self.text(sign) == ":"
                && self.tokens[name].kind == Tok::Word
                && let Some((declared, end)) = self.written_type(self.after(sign))
            {
                members.push(Member {
                    name,
                    declared,
                    optional,
                });
                at = end;
            }
            // The rest of a member without a plain type, and its separator.
            let mut last = self.before(at).unwrap_or(at);
            while at < close
                && !matches!(self.text(at), ";" | ",")
                && !(at > name && self.ends(at, last) && self.text(last) != ":")
            {
                last = match self.text(at) {
                    "(" | "[" | "{" => self.closing(at).unwrap_or(close),
                    _ => at,
                };
                at = self.after(last);
            }
            if matches!(self.text(at), ";" | ",") {
                at = self.after(at);
            }
        }
    }

    /// The type of `{ .. } satisfies Store` and `{ .. } as Store`.
    fn judged(&self, open: usize, close: usize) -> Option<(usize, &'s str)> {
        let word = self.after(close);
        if !matches!(self.text(word), "satisfies" | "as") {
            return None;
        }
        let (declared, _) = self.written_type(self.after(word))?;
        (declared != "const").then_some((open, declared))
    }

    /// Source between two tokens, unless it is too long to keep.
    fn span(&self, first: usize, last: usize) -> Option<&'s str> {
        let start = self.tokens.get(first)?.start as usize;
        let text = self
            .source
            .get(start..self.tokens.get(last)?.end as usize)?;
        (!text.is_empty() && text.len() <= LONGEST_VALUE).then_some(text)
    }

    /// The type that starts at `first` and the token behind it.
    fn written_type(&self, first: usize) -> Option<(&'s str, usize)> {
        let mut angles = 0_usize;
        let mut last = first;
        let mut at = first;
        loop {
            match self.text(at) {
                "" if angles == 0 && at > first => break,
                "" => return None,
                "=" if self.text(at + 1) == ">" => at += 1,
                "," | ")" | "]" | "}" | "=" | ";" | ":" | "?" if angles == 0 => break,
                "|" if self.text(at + 1) == "|" => break,
                "<" => angles += 1,
                ">" => angles = angles.checked_sub(1)?,
                "(" | "[" | "{" => at = self.closing(at)?,
                _ => {}
            }
            last = at;
            at = self.after(at);
            if angles == 0 && !matches!(self.text(last), "|" | "&") && self.ends(at, last) {
                break;
            }
        }
        (at > first)
            .then(|| self.span(first, last))
            .flatten()
            .map(|text| (text, at))
    }

    /// The brace that opens a body behind the result type at `colon`: `(): Store {`,
    /// `(): Promise<{ id: string }> => {`.
    fn declared_body(&self, colon: usize) -> Option<usize> {
        let mut at = self.after(colon);
        let mut before = ":";
        let mut angles = 0_usize;
        loop {
            let text = self.text(at);
            match text {
                "{" if angles == 0 && !matches!(before, ":" | "|" | "&" | "is") => return Some(at),
                "{" | "(" | "[" => at = self.closing(at)?,
                "<" => angles += 1,
                ">" if before != "=" => angles = angles.checked_sub(1)?,
                "" | ";" | ")" | "]" | "}" => return None,
                "," | "?" | ":" if angles == 0 => return None,
                _ => {}
            }
            before = text;
            at = self.after(at);
        }
    }

    /// The bracket that closes the one at `open`.
    fn closing(&self, open: usize) -> Option<usize> {
        let close = *self.mates.get(open)? as usize;
        (close < self.tokens.len()).then_some(close)
    }

    /// The names that parameters bind; their types and default values name something else.
    fn bind(&self, parameters: std::ops::Range<usize>, names: &mut Names<'s>) {
        let mut patterns = 0_usize;
        let mut skipped = false;
        let mut at = parameters.start;
        while at < parameters.end {
            match self.text(at) {
                "{" | "[" if !skipped => patterns += 1,
                "}" | "]" => {
                    patterns = patterns.saturating_sub(1);
                    skipped = false;
                }
                "(" | "{" | "[" => at = self.closing(at).unwrap_or(parameters.end),
                "<" if skipped => {
                    let mut angles = 0_usize;
                    while at < parameters.end {
                        match self.text(at) {
                            "<" => angles += 1,
                            ">" if self.text(at - 1) != "=" => angles -= 1,
                            _ => {}
                        }
                        if angles == 0 {
                            break;
                        }
                        at += 1;
                    }
                }
                "," => skipped = false,
                ":" if patterns == 0 => skipped = true,
                "=" => skipped = true,
                word if !skipped && self.tokens[at].kind == Tok::Word => {
                    names.hide(word);
                }
                _ => {}
            }
            at += 1;
        }
    }

    fn words(&self, range: std::ops::Range<usize>) -> Vec<&'s str> {
        range
            .filter(|&at| self.tokens[at].kind == Tok::Word)
            .map(|at| self.text(at))
            .collect()
    }

    /// The tokens of the names that the declaration at `keyword` binds.
    fn declared(&self, keyword: usize) -> std::ops::Range<usize> {
        let first = self.after(keyword);
        let end = match self.text(first) {
            "{" | "[" => self.closing(first).unwrap_or(first),
            _ => first + 1,
        };
        first..end.min(self.tokens.len())
    }

    /// Name and value of `const name = host.disk`.
    fn alias(&self, keyword: usize) -> Option<(usize, &'s str)> {
        let name = self.after(keyword);
        let first = self.after(self.after(name));
        if self.text(self.after(name)) != "="
            || self.tokens.get(first)?.kind != Tok::Word
            || self.tokens[name].kind != Tok::Word
            || NO_VALUE.contains(&self.text(first))
        {
            return None;
        }
        let mut last = first;
        while self.text(self.after(last)) == "." {
            last = self.after(self.after(last));
        }
        let end = self.tokens.get(last)?.end as usize;
        let value = &self.source[self.tokens[first].start as usize..end];
        (self.ends(self.after(last), last) && is_path(value)).then_some((name, value))
    }

    /// `var self = this`, which no code gives another value.
    fn is_self(&self, keyword: usize) -> bool {
        let sign = self.after(self.after(keyword));
        let value = self.after(sign);
        matches!(self.text(keyword), "let" | "var")
            && self.text(sign) == "="
            && self.text(value) == "this"
            && self.ends(self.after(value), value)
    }

    /// Name and values of `const log = options.log || new Log()` in JavaScript.
    fn either(&self, keyword: usize) -> Vec<(usize, String)> {
        let name = self.after(keyword);
        let sign = self.after(name);
        if self.typed
            || self.text(keyword) == "function"
            || self.text(sign) != "="
            || self.tokens[name].kind != Tok::Word
        {
            return Vec::new();
        }
        let values = self.written_alternatives(self.after(sign));
        values
            .filter(|(text, end)| text.contains(" || ") && self.ends(self.after(*end), *end))
            .map(|(text, _)| vec![(name, text)])
            .unwrap_or_default()
    }

    /// Names and values of `const name = stores[0]`, `this.store!` or `Object.values(stores)` and
    /// of `const [store, disk] = open()`. Every other call is a binding of its own.
    /// Inside of a function (`local`) also functions and objects: `const make = () => new Row()`.
    fn taken_out(&self, keyword: usize, local: bool) -> Vec<(usize, String)> {
        let first = self.after(keyword);
        let object = self.text(first) == "{";
        let last = match self.text(first) {
            "[" | "{" if self.typed => self.closing(first).unwrap_or(first),
            _ => first,
        };
        let sign = self.after(last);
        if !self.typed
            || self.text(sign) != "="
            || last == first && self.tokens.get(first).is_none_or(|it| it.kind != Tok::Word)
        {
            return Vec::new();
        }
        let first_value = self.after(sign);
        let Some((value, end, alternatives)) = self
            .written_value(first_value)
            .filter(|(_, end)| self.ends(self.after(*end), *end))
            .map(|(value, end)| (value, end, false))
            .or_else(|| {
                let (value, end) = self.written_alternatives(first_value)?;
                Some((value, end, true))
            })
            .or_else(|| {
                let code = local || self.spreads(first_value);
                let code = code && last == first;
                let (value, end) = code.then(|| self.written_code(first_value))??;
                Some((value, end, true))
            })
        else {
            return Vec::new();
        };
        let own = alternatives
            || last != first
            || !value.ends_with(')')
            || LISTED.iter().any(|name| value.starts_with(name))
            || value.contains("=>");
        if own && self.ends(self.after(end), end) {
            let mut names = self.pattern_names(first, last, &value);
            if object {
                names.retain(|(_, taken)| is_nested(taken, &value));
            }
            names
        } else {
            Vec::new()
        }
    }

    /// The names that patterns inside the pattern of a typed parameter bind:
    /// `({ scope: { context } }: Node) => {`. The queries read the outer pattern.
    fn nested_parameters(
        &self,
        open: usize,
        close: usize,
        declared: Option<usize>,
    ) -> Vec<(Alias, u32)> {
        let mut found: Vec<(usize, String)> = Vec::new();
        if !self.typed {
            return Vec::new();
        }
        let mut at = self.after(open);
        while at < close {
            if self.text(at) == "{"
                && let Some((last, written)) = self.destructured_parameter(at)
            {
                let value = format!("(_ as {written})");
                let mut names = self.pattern_names(at, last, &value);
                names.retain(|(_, taken)| is_nested(taken, &value));
                found.extend(names);
            }
            at = match self.text(at) {
                "(" | "[" | "{" => self.closing(at).map_or(close, |end| self.after(end)),
                _ => self.after(at),
            };
        }
        // `function (this: Row) {`
        let this = self.after(open);
        if self.text(this) == "this"
            && let colon = self.after(this)
            && self.text(colon) == ":"
            && let Some((declared, _)) = self.written_type(self.after(colon))
        {
            found.push((this, format!("(_ as {declared})")));
        }
        if found.is_empty()
            && let Some(call) = self.before(open)
        {
            let visited = self.visited_pattern(self.after(open), call);
            found.extend(visited.unwrap_or_default());
            if found.is_empty() {
                found.extend(
                    self.constructor_callback(open, close, call)
                        .unwrap_or_default(),
                );
            }
        }
        self.seen_inside(found, close, declared)
    }

    /// `names` as local variables of the body behind the parameters that end at `close`.
    fn seen_inside(
        &self,
        found: Vec<(usize, String)>,
        close: usize,
        declared: Option<usize>,
    ) -> Vec<(Alias, u32)> {
        if found.is_empty() {
            return Vec::new();
        }
        let next = self.after(close);
        let body = declared.unwrap_or(if self.arrow(next) {
            self.after(next + 1)
        } else {
            next
        });
        let last = match self.text(body) {
            "{" => self.closing(body),
            _ => Some(self.statement_end(body)),
        };
        let visible = self
            .tokens
            .get(body)
            .zip(last.and_then(|last| self.tokens.get(last)))
            .map(|(first, last)| (first.start, last.end));
        let Some((start, end)) = visible else {
            return Vec::new();
        };
        found
            .into_iter()
            .map(|(name, value)| (Alias { name, value, end }, start))
            .collect()
    }

    /// `stores.get(id) || (store as Store)`, `small ? disk : this.store!` as `a || b`, or one
    /// value behind a cast to more than a name.
    fn written_alternatives(&self, first: usize) -> Option<(String, usize)> {
        let mut at = first;
        let mut last = first;
        let mut question = None;
        while !self.ends(at, last) || at == first {
            match self.text(at) {
                "" => return None,
                "(" | "[" | "{" => at = self.closing(at)?,
                "?" if matches!(self.text(at + 1), "." | "?") => at += 1,
                "?" => question = question.or(Some(at)),
                _ => {}
            }
            last = at;
            at = self.after(at);
        }
        let mut values = Vec::new();
        let mut next = question.map_or(first, |question| self.after(question));
        loop {
            let (value, end) = self.written_operand(next)?;
            values.extend(value);
            let sign = self.after(end);
            next = match self.text(sign) {
                "|" | "?" if question.is_none() && self.text(sign + 1) == self.text(sign) => {
                    self.after(sign + 1)
                }
                ":" if question.is_some() && values.len() < 2 => self.after(sign),
                _ if self.ends(sign, end) => {
                    let text = values.join(" || ");
                    return (!values.is_empty() && text.len() <= LONGEST_VALUE)
                        .then_some((text, end));
                }
                _ => return None,
            };
        }
    }

    /// One alternative and its last token; `null` and `undefined` give no value.
    fn written_operand(&self, at: usize) -> Option<(Option<String>, usize)> {
        if matches!(self.text(at), "null" | "undefined") {
            return Some((None, at));
        }
        let angle = self.typed && self.text(at) == "<";
        let (mut value, mut last) = if angle {
            // `<Row>value`
            let mut close = self.after(at);
            while self.text(close) != ">" {
                let name = self.tokens.get(close)?.kind == Tok::Word || self.text(close) == ".";
                close = name.then(|| self.after(close))?;
            }
            let (_, last) = self.written_operand(self.after(close))?;
            let declared = self.span(self.after(at), self.before(close)?)?;
            (Some(format!("(_ as {declared})")), last)
        } else if self.text(at) == "(" {
            let close = self.closing(at)?;
            let (value, end) = self.written_operand(self.after(at))?;
            (self.after(end) == close).then_some((value, close))?
        } else {
            let (value, last) = self.written_value(at)?;
            (Some(value), last)
        };
        let word = self.after(last);
        // `this.store ??= new Store()` gives either side, `this.store = open()` the right one.
        let sign = self.text(word);
        let kept =
            matches!(sign, "?" | "|") && self.text(word + 1) == sign && self.text(word + 2) == "=";
        if kept || sign == "=" && !matches!(self.text(word + 1), "=" | ">") {
            let (assigned, last) =
                self.written_operand(self.after(if kept { word + 2 } else { word }))?;
            let sides = value.filter(|_| kept).into_iter().chain(assigned);
            let text = sides.collect::<Vec<_>>().join(" || ");
            return Some(((!text.is_empty()).then_some(text), last));
        }
        if sign == "as" {
            let (declared, _) = self.written_type(self.after(word))?;
            // `row as unknown as Row`: the last one counts.
            let target = typescript_text::cast(declared).map_or(declared, |at| &declared[at..]);
            if target != "const" {
                value = Some(format!("(_ as {target})"));
            }
            last = self.last_of(self.after(word), declared)?;
        }
        Some((value, last))
    }

    /// Last token of the text `text` that starts at the token `first`.
    fn last_of(&self, first: usize, text: &str) -> Option<usize> {
        let end = self.tokens.get(first)?.start as usize + text.len();
        (first..self.tokens.len()).find(|&at| self.tokens[at].end as usize == end)
    }

    /// The names of `for (const [id, store] of stores)` with what each of them takes out.
    fn loop_parts(&self, keyword: usize) -> Option<Vec<(Alias, u32)>> {
        let mut open = self.after(keyword);
        if self.text(open) == "await" {
            open = self.after(open);
        }
        let declaration = self.after(open);
        if self.text(open) != "(" || !matches!(self.text(declaration), "const" | "let") {
            return None;
        }
        let pattern = self.after(declaration);
        let last = match self.text(pattern) {
            "[" | "{" => self.closing(pattern)?,
            _ => pattern,
        };
        let sign = self.after(last);
        if self.text(sign) != "of" {
            return None;
        }
        let first = self.after(sign);
        let (value, end) = self.written_value(first)?;
        let close = self.after(end);
        // `for (const store of stores)` is a binding of the queries.
        if self.text(close) != ")" || pattern == last && first == end {
            return None;
        }
        let body = self.after(close);
        let end = if self.text(body) == "{" {
            self.closing(body)?
        } else {
            self.statement_end(body)
        };
        let visible = (self.tokens.get(body)?.start, self.tokens.get(end)?.end);
        let item = format!("{value}.{}", facts::STEP_ITEM);
        Some(
            self.pattern_names(pattern, last, &item)
                .into_iter()
                .map(|(name, value)| {
                    let end = visible.1;
                    (Alias { name, value, end }, visible.0)
                })
                .collect(),
        )
    }

    /// The names a pattern binds, each as the part of `value` it takes: `[id, store]`,
    /// `{ store, disk: local }`, `{ host: { disk } }`. Default values bind nothing here.
    fn pattern_names(&self, first: usize, last: usize, value: &str) -> Vec<(usize, String)> {
        let list = match self.text(first) {
            "[" => true,
            "{" => false,
            _ => return vec![(first, value.to_owned())],
        };
        let mut names = Vec::new();
        let mut position = 0;
        let mut at = self.after(first);
        while at < last {
            let mut end = at;
            while end < last && self.text(end) != "," {
                end = match self.text(end) {
                    "(" | "[" | "{" => self.closing(end).map_or(last, |close| self.after(close)),
                    _ => self.after(end),
                };
            }
            let (name, step) = if list {
                (at, format!("{}{position}", facts::STEP_TUPLE_PART))
            } else if self.text(self.after(at)) == ":" {
                (self.after(self.after(at)), self.text(at).to_owned())
            } else {
                (at, self.text(at).to_owned())
            };
            let part = format!("{value}.{step}");
            if part.len() > LONGEST_VALUE {
                return names;
            }
            if matches!(self.text(name), "{" | "[") {
                if let Some(close) = self.closing(name).filter(|&close| self.after(close) == end) {
                    names.extend(self.pattern_names(name, close, &part));
                }
            } else if self.after(name) == end && self.tokens[name].kind == Tok::Word {
                names.push((name, part));
            }
            position += 1;
            at = if end < last { self.after(end) } else { last };
        }
        names
    }

    /// Last token of the statement at `at`.
    fn statement_end(&self, mut at: usize) -> usize {
        loop {
            let next = self.after(at);
            match self.text(at) {
                ";" | "" => return at.min(self.tokens.len() - 1),
                "(" | "[" | "{" => match self.closing(at) {
                    Some(close) => at = close,
                    None => return at,
                },
                _ if self.ends(next, at) || matches!(self.text(next), ")" | "]") => return at,
                _ => at = next,
            }
            if self.ends(self.after(at), at) {
                return at;
            }
        }
    }

    /// `new Store<string>(path)` as a value of that type, `new Set(stores)` as the list of what
    /// `stores` holds, and its last token.
    fn written_construction(&self, at: usize) -> Option<(String, usize)> {
        let name = self.after(at);
        let mut last = name;
        while self.text(self.after(last)) == "." {
            last = self.after(self.after(last));
        }
        if self.tokens.get(last)?.kind != Tok::Word || NO_VALUE.contains(&self.text(name)) {
            return None;
        }
        let close = self.arguments(last);
        let open = self.after(last);
        if let Some(close) = close
            && self.typed
            && self.text(name) == "Set"
            && self.text(open) == "("
            && let Some((value, end)) = self.written_value(self.after(open))
            && self.after(end) == close
        {
            return Some((format!("Array.from({value})"), close));
        }
        Some((
            format!("(_ as {})", self.span(name, last)?),
            close.unwrap_or(last),
        ))
    }

    /// A chain of members, indexes and calls as the resolver steps through it, and its last token:
    /// `this.stores![name]?.open(path)` is `this.stores[].open()`.
    fn written_value(&self, at: usize) -> Option<(String, usize)> {
        self.written_until(at, usize::MAX)
    }

    /// The same up to the token `stop`.
    fn written_until(&self, at: usize, stop: usize) -> Option<(String, usize)> {
        let word = self.text(at);
        if word == "await" {
            return self.written_until(self.after(at), stop);
        }
        // `[...stores]` lists what `stores` holds.
        let (mut text, mut last) = if word == "[" && self.text(at + 1) != "." {
            self.written_list(at)?
        } else if word == "[" {
            let close = self.closing(at)?;
            let first = (at + 1..=at + 3)
                .all(|dot| self.text(dot) == ".")
                .then_some(at + 4)?;
            let (value, last) = self.written_value(first)?;
            (self.after(last) == close).then(|| (format!("Array.from({value})"), close))?
        } else if word == "new" {
            self.written_construction(at)?
        } else if self.tokens.get(at)?.kind == Tok::Word && !NO_VALUE.contains(&word) {
            (word.to_owned(), at)
        } else {
            return None;
        };
        while last != stop {
            let next = self.after(last);
            match self.text(next) {
                "." => {
                    last = self.after(next);
                    text.push('.');
                    if self.text(last) == "#" {
                        text.push('#');
                        last = self.after(last);
                    }
                    if self.tokens.get(last)?.kind != Tok::Word {
                        return None;
                    }
                    text.push_str(self.text(last));
                }
                "!" if self.text(self.after(next)) != "=" => last = next,
                "?" if self.text(next + 1) == "." => {
                    last = next;
                    if matches!(self.text(next + 2), "[" | "(") {
                        last = next + 1;
                    }
                }
                "[" => {
                    let close = self.closing(next)?;
                    let index = self.after(next);
                    let number = self.after(index) == close
                        && self.text(index).bytes().all(|byte| byte.is_ascii_digit());
                    text.push('[');
                    text.push_str(if number { self.text(index) } else { "" });
                    text.push(']');
                    last = close;
                }
                "(" | "<" => {
                    let Some(close) = self.arguments(last) else {
                        break;
                    };
                    let listed = LISTED.contains(&text.as_str());
                    let first = self.after(self.after(last));
                    let behind = self.tokens[last].end as usize;
                    let told = self.source.get(behind..).filter(|_| self.typed && !listed);
                    if let Some(told) = told.and_then(typescript_text::told_arguments) {
                        text.push_str(&told);
                        last = close;
                        continue;
                    }
                    text.push('(');
                    if listed {
                        text.push_str(&self.written_value(first)?.0);
                    } else if let Some((_, method)) = text.trim_end_matches('(').rsplit_once('.')
                        && first < close
                        && let Some(arguments) = self.span(first, close)
                        && let Some(arguments) = arguments.strip_suffix(')')
                        && let Some(told) = typescript_text::telling_argument(method, arguments)
                    {
                        text.push_str(&told);
                    }
                    text.push(')');
                    last = close;
                }
                _ => break,
            }
            if text.len() > LONGEST_VALUE {
                return None;
            }
        }
        Some((text, last))
    }

    /// `[load(), 1]` as `[load(),_]` and its last token; a list of literals says nothing.
    fn written_list(&self, open: usize) -> Option<(String, usize)> {
        const MOST: usize = 8;
        let close = self.closing(open)?;
        let mut parts = Vec::new();
        let mut at = self.after(open);
        while at < close {
            if parts.len() == MOST {
                return None;
            }
            let written = self.written_value(at).filter(|(_, last)| {
                let next = self.after(*last);
                next == close || self.text(next) == ","
            });
            parts.push(written.map_or_else(|| "_".to_owned(), |(text, _)| text));
            while at < close && self.text(at) != "," {
                at = match self.text(at) {
                    "(" | "[" | "{" => self.after(self.closing(at)?),
                    _ => self.after(at),
                };
            }
            at = if at < close { self.after(at) } else { close };
        }
        parts
            .iter()
            .any(|part| part != "_")
            .then(|| (format!("[{}]", parts.join(",")), close))
    }

    /// Name, first token and text of the value in `const name = value`.
    fn constant_value(&self, keyword: usize, names: &Names<'s>) -> Option<(usize, usize, String)> {
        let name = self.after(keyword);
        let sign = self.after(name);
        let value = self.after(sign);
        if self.tokens.get(name)?.kind != Tok::Word {
            return None;
        }
        if self.typed && self.text(sign) == ":" {
            // `const store: Store = open()` is a store, whatever `open` declares.
            let mut last = value;
            while self.text(self.after(last)) == "." {
                last = self.after(self.after(last));
            }
            let end = self.tokens.get(last)?.end as usize;
            let written = &self.source[self.tokens.get(value)?.start as usize..end];
            // `declare const store: Store;` has no value.
            let next = self.after(last);
            if (self.text(next) == "=" || self.ends(next, last)) && is_path(written) {
                return Some((name, value, format!("new {written}()")));
            }
            let (declared, _) = self.written_type(value).filter(|_| names.module)?;
            return Some((name, value, module_type(declared)?));
        }
        if self.text(sign) != "=" {
            return None;
        }
        if let Some(known) = self.value(value, names) {
            return Some((name, value, known));
        }
        // `const store = open() as Store<string>`
        let cast = (self.typed && names.module)
            .then(|| self.written_operand(value))
            .flatten()
            .filter(|(_, last)| self.ends(self.after(*last), *last))?;
        let cast = cast.0?;
        let declared = cast.strip_prefix("(_ as ")?.strip_suffix(')')?;
        Some((name, value, module_type(declared)?))
    }

    /// What `=> value` at `arrow` gives back; a brace opens a body instead.
    fn arrow_result(&self, arrow: usize, names: &Names<'s>) -> Option<Returned<'s>> {
        let at = self.after(self.after(arrow));
        match self.text(at) {
            "{" => None,
            "new" => self.constructed(at).map(Returned::New),
            _ => None,
        }
        .or_else(|| {
            (self.text(at) != "{")
                .then(|| self.value(at, names))
                .flatten()
                .map(Returned::Value)
        })
    }

    /// The same for a function that counts whatever it gives back: its calls hand it something.
    fn arrow_returned(&self, arrow: usize, names: &Names<'s>) -> Option<Returned<'s>> {
        let body = self.text(self.after(self.after(arrow))) == "{";
        let known = self.arrow_result(arrow, names);
        known.or_else(|| (!body).then_some(Returned::Unknown))
    }

    /// The whole expression at `at` in the form of [`facts::VALUE_PREFIX`].
    fn value(&self, at: usize, names: &Names<'s>) -> Option<String> {
        let (text, last) = self.operand(at, names, 0)?;
        let next = self.after(last);
        let over = matches!(self.text(next), ")" | "]" | ",") || self.ends(next, last);
        (over && text.len() <= LONGEST_VALUE).then_some(text)
    }

    /// An operand with its members and calls, and its last token.
    fn operand(&self, at: usize, names: &Names<'s>, depth: usize) -> Option<(String, usize)> {
        if depth > 8 {
            return None;
        }
        let word = self.text(at);
        let (mut text, mut last) = match word {
            "await" => return self.operand(self.after(at), names, depth + 1),
            "(" => {
                let (inner, last) = self.operand(self.after(at), names, depth + 1)?;
                let close = self.after(last);
                (self.text(close) == ")").then_some((inner, close))?
            }
            "new" => {
                let first = self.after(at);
                let mut last = first;
                while self.text(self.after(last)) == "." {
                    last = self.after(self.after(last));
                }
                let class = self.source.get(
                    self.tokens.get(first)?.start as usize..self.tokens.get(last)?.end as usize,
                )?;
                let known = names.value(class.split('.').next()?)?;
                if !is_path(class) || !class.starts_with(known.as_str()) {
                    return None;
                }
                last = self.arguments(last).unwrap_or(last);
                (format!("new {class}()"), last)
            }
            "{" => (self.object(at, names, depth)?, self.closing(at)?),
            "this" => ("this".to_owned(), at),
            _ if self.tokens.get(at)?.kind == Tok::Word
                && is_path(word)
                && !NO_VALUE.contains(&word) =>
            {
                (names.value(word)?, at)
            }
            _ => return None,
        };
        loop {
            let next = self.after(last);
            match self.text(next) {
                "." => {
                    last = self.after(next);
                    if self.tokens.get(last)?.kind != Tok::Word {
                        return None;
                    }
                    text.push('.');
                    text.push_str(self.text(last));
                }
                "?" | "!" if self.text(next + 1) == "." => last = next,
                "(" | "<" => {
                    let Some(end) = self.arguments(last) else {
                        break;
                    };
                    last = end;
                    text.push_str("()");
                }
                _ => break,
            }
        }
        Some((text, last))
    }

    /// The parenthesis behind the arguments of a call: `(..)`, `<Store>(..)`.
    fn arguments(&self, callee: usize) -> Option<usize> {
        let mut at = self.after(callee);
        if self.typed && self.text(at) == "<" {
            let mut angles = 0_usize;
            loop {
                match self.text(at) {
                    "<" => angles += 1,
                    ">" if self.text(at - 1) != "=" => angles -= 1,
                    "(" | "[" | "{" => at = self.closing(at)?,
                    "" | ";" | ")" | "}" | "]" => return None,
                    _ => {}
                }
                at = self.after(at);
                if angles == 0 {
                    break;
                }
            }
        }
        (self.text(at) == "(").then(|| self.closing(at)).flatten()
    }

    /// `{ store: new Store(), limit: 3 }` as `{store:new Store();}`: the members with a value.
    fn object(&self, open: usize, names: &Names<'s>, depth: usize) -> Option<String> {
        let close = self.closing(open)?;
        let mut members: Vec<(&str, String)> = Vec::new();
        let mut at = self.after(open);
        while at < close {
            let key = self.text(at);
            let sign = self.after(at);
            let value = match self.text(sign) {
                "," | "}" if is_path(key) => names.value(key),
                ":" => {
                    let first = self.after(sign);
                    self.operand(first, names, depth + 1)
                        .filter(|&(_, last)| matches!(self.text(self.after(last)), "," | "}"))
                        .map(|(text, _)| text)
                }
                _ => None,
            };
            if key == "." {
                // `...rest` may replace every member before it.
                members.clear();
            }
            members.retain(|member| member.0 != key);
            if let Some(value) = value.filter(|_| is_path(key)) {
                members.push((key, value));
            }
            while at < close && self.text(at) != "," {
                if matches!(self.text(at), "(" | "[" | "{") {
                    at = self.closing(at)?;
                }
                at = self.after(at);
            }
            at = self.after(at);
        }
        let mut text = String::from("{");
        for (key, value) in members {
            if text.len() + key.len() + value.len() + 3 <= LONGEST_VALUE {
                text.extend([key, ":", &value, ";"]);
            }
        }
        text.push('}');
        (text.len() > 2).then_some(text)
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
            doc: names
                .iter()
                .flatten()
                .find_map(|&name| self.doc(name))
                .filter(|_| !self.typed),
            returned: Returned::Nothing,
            fields: Vec::new(),
            given: Vec::new(),
            generator,
            declared: None,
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
    fn returned(&self, at: usize, names: &Names<'s>) -> Returned<'s> {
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
            _ => match self.constructed(value).or_else(|| self.guarded(at)) {
                Some(class) => Returned::New(class),
                None => self
                    .value(value, names)
                    .map_or(Returned::Unknown, Returned::Value),
            },
        }
    }

    /// The class of `store` where `if (store instanceof Store) return store` returns it.
    fn guarded(&self, at: usize) -> Option<&'s str> {
        let value = self.after(at);
        let mut close = self.before(at)?;
        if self.text(close) == "{" {
            close = self.before(close)?;
        }
        let mut first = self.before(close)?;
        let last = first;
        while self.text(self.before(first)?) == "." {
            first = self.before(self.before(first)?)?;
        }
        let guard = self.before(first)?;
        let name = self.before(guard)?;
        let open = self.before(name)?;
        let class = &self.source[self.tokens[first].start as usize..self.tokens[last].end as usize];
        (self.text(close) == ")"
            && self.text(guard) == "instanceof"
            && self.text(open) == "("
            && self.text(self.before(open)?) == "if"
            && self.tokens[name].kind == Tok::Word
            && self.text(name) == self.text(value)
            && self.ends(self.after(value), value)
            && is_path(class))
        .then_some(class)
    }

    /// Whether the expression up to `last` is over at `at`.
    pub(super) fn ends(&self, at: usize, last: usize) -> bool {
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

    fn state(
        &self,
        function: &Function<'s>,
        symbols: &[Symbol],
        scope_of: &dyn Fn(usize) -> Option<u32>,
        stated: &mut Stated,
    ) {
        let documented = || {
            let doc = function.doc?;
            let (_, written, _) = tags(doc).find(|tag| tag.0.starts_with("return"))?;
            single_type(written)
        };
        let returned = match &function.returned {
            Returned::This => Some("this".into()),
            Returned::New(class) => Some((*class).into()),
            Returned::Value(value) => {
                let class = value
                    .strip_prefix("new ")
                    .and_then(|value| value.strip_suffix("()"));
                match class.filter(|class| is_path(class)) {
                    Some(class) => Some(class.into()),
                    None => documented()
                        .or_else(|| Some(format!("{}{value}", facts::VALUE_PREFIX).into())),
                }
            }
            Returned::Nothing | Returned::Unknown => documented(),
        };
        let declared = self.symbol(function, symbols, scope_of);
        let declared = declared.map(|scope| (scope, &symbols[scope as usize]));
        if let Some(result) =
            returned.filter(|_| !function.generator && !function.declared.is_some())
            && let Some((scope, symbol)) = declared
            && (result.as_str() != "this" || symbol.kind() == SymKind::Method)
        {
            stated.bindings.push(Binding {
                scope: Some(scope),
                name: String::new().into(),
                type_name: result,
                line: symbol.line,
                visibility: None,
                value_byte: facts::NO_BYTE,
                declared: true,
            });
        }
        if self.typed {
            return;
        }
        for &(field, value, class) in &function.fields {
            let written = if class {
                Some(value.to_owned())
            } else {
                function
                    .doc
                    .filter(|_| self.parameter(function, value).is_some())
                    .and_then(|doc| parameter_type(doc, value))
                    .map(|name| name.to_string())
            };
            let given = function.given.iter().find(|given| given.0 == field);
            let written = written.or_else(|| given.map(|given| given.1.clone()));
            if let Some(type_name) = written {
                let position = self.tokens[field].start as usize;
                stated
                    .fields
                    .push((position, self.text(field).to_owned(), type_name));
            }
        }
        for (field, given) in &function.given {
            if !function.fields.iter().any(|known| known.0 == *field) {
                let (position, name) = (self.tokens[*field].start, self.text(*field));
                let field = (position as usize, name.to_owned(), given.clone());
                stated.fields.push(field);
            }
        }
        let Some(doc) = function.doc else {
            return;
        };
        for (_, written, rest) in tags(doc).filter(|tag| tag.0 == "param") {
            let name = parameter_name(rest);
            let Some(type_name) = single_type(written) else {
                continue;
            };
            let Some(at) = self.parameter(function, name) else {
                continue;
            };
            let token = self.tokens[at];
            stated.bindings.push(Binding {
                scope: scope_of(token.start as usize),
                name: name.into(),
                type_name,
                line: token.line,
                visibility: u32::try_from(function.end).ok().map(|end| token.start..end),
                value_byte: token.start,
                declared: false,
            });
        }
    }

    /// The symbol that a function is.
    fn symbol(
        &self,
        function: &Function<'_>,
        symbols: &[Symbol],
        scope_of: &dyn Fn(usize) -> Option<u32>,
    ) -> Option<u32> {
        function.names.iter().flatten().find_map(|&name| {
            let scope = scope_of(self.tokens[name].start as usize)?;
            let symbol = &symbols[scope as usize];
            let same =
                symbol.name.as_str() == self.text(name) && symbol.line <= self.tokens[name].line;
            same.then_some(scope)
        })
    }

    /// What a constant of the module holds, for the files that import it.
    fn constant(&self, name: usize, value: &str, symbols: &[Symbol], bindings: &mut Vec<Binding>) {
        let line = self.tokens[name].line;
        let symbol = symbols.iter().position(|symbol| {
            symbol.parent.is_none()
                && symbol.line == line
                && *symbol.name == *self.text(name)
                && matches!(symbol.kind(), SymKind::Const | SymKind::Var)
        });
        if let Some(scope) = symbol.and_then(|index| u32::try_from(index).ok()) {
            bindings.push(Binding {
                scope: Some(scope),
                name: String::new().into(),
                type_name: if value.starts_with(facts::FULL_TYPE_PREFIX) {
                    value.into()
                } else {
                    format!("{}{value}", facts::VALUE_PREFIX).into()
                },
                line,
                visibility: None,
                value_byte: facts::NO_BYTE,
                declared: true,
            });
        }
    }

    /// `Truck.prototype = Object.create(Car.prototype)`, `Truck.prototype = new Car()`,
    /// `Object.setPrototypeOf(Truck.prototype, Car.prototype)` and `util.inherits(Truck, Car)`.
    fn inherits(&self, symbols: &[Symbol], found: &mut Vec<Ref>) {
        for (at, token) in self.tokens.iter().enumerate() {
            if token.kind != Tok::Word || !matches!(token.end - token.start, 8 | 9) {
                continue;
            }
            let (class, base) = match self.text(at) {
                "inherits" if self.text(at + 1) == "(" && self.text(at + 3) == "," => {
                    (at + 2, at + 4)
                }
                "prototype" if at >= 2 && self.text(at - 1) == "." => {
                    let next = |offset: usize| self.text(at + offset);
                    let base = match (next(1), next(2)) {
                        ("=", "new") => at + 3,
                        ("=", "Object")
                            if next(3) == "." && next(4) == "create" && next(5) == "(" =>
                        {
                            at + 6
                        }
                        (",", _) if at >= 4 && self.text(at - 4) == "setPrototypeOf" => at + 2,
                        (".", "__proto__") if next(3) == "=" => at + 4,
                        _ => continue,
                    };
                    (at - 2, base)
                }
                _ => continue,
            };
            let mut last = base;
            while self.text(last + 1) == "." && self.text(last + 2) != "prototype" {
                last += 2;
            }
            let instance = matches!(self.text(base - 1), "new") || self.text(at) == "inherits";
            let (Some(first), Some(end)) = (self.tokens.get(base), self.tokens.get(last)) else {
                continue;
            };
            let path = &self.source[first.start as usize..end.end as usize];
            if first.kind != Tok::Word
                || !is_path(path)
                || !instance && self.text(last + 2) != "prototype"
            {
                continue;
            }
            let Some(scope) = top_level(symbols, self.text(class)) else {
                continue;
            };
            let (qualifier, name) = match path.rsplit_once('.') {
                Some((qualifier, name)) => (Some(qualifier.into()), name),
                None => (None, path),
            };
            found.push(Ref {
                kind: RefKind::Inherit,
                name: name.into(),
                qualifier,
                scope: Some(scope),
                line: end.line,
                byte: end.start,
                arity: facts::NO_ARITY,
            });
        }
    }

    /// The functions of `return { open() {} }` where a `Store` is declared: a method implements
    /// the member of its name, any other value uses it.
    fn literal_members(
        &self,
        objects: &[(usize, &'s str)],
        symbols: &[Symbol],
        scope_of: &dyn Fn(usize) -> Option<u32>,
        found: &mut Vec<Ref>,
    ) {
        for &(open, declared) in objects {
            let declared = declared
                .strip_prefix("Promise<")
                .and_then(|inner| inner.strip_suffix('>'))
                .unwrap_or(declared);
            let interface = typescript_text::plain_name(declared);
            for (name, kept) in self.object_functions(open) {
                let mut reference = self.member_read(name, format!("(_ as {declared})"), scope_of);
                let method = reference.scope.is_some_and(|scope| {
                    let symbol = &symbols[scope as usize];
                    symbol.kind() == SymKind::Method
                        && symbol.line == reference.line
                        && *symbol.name == *reference.name
                });
                if let Some(interface) = interface.filter(|_| method && kept) {
                    reference.kind = RefKind::ImplementLiteral;
                    reference.name = interface.into();
                    reference.qualifier = None;
                }
                found.push(reference);
            }
        }
    }

    fn member_read(
        &self,
        name: usize,
        qualifier: String,
        scope_of: &dyn Fn(usize) -> Option<u32>,
    ) -> Ref {
        let token = self.tokens[name];
        let text = self.text(name).trim_matches(['"', '\'']);
        let private = name > 0 && self.text(name - 1) == "#";
        Ref {
            kind: RefKind::Value,
            name: if private {
                format!("#{text}").into()
            } else {
                text.into()
            },
            qualifier: Some(qualifier.into()),
            scope: scope_of(token.start as usize),
            line: token.line,
            byte: token.start,
            arity: facts::NO_ARITY,
        }
    }

    /// Members that are read without a call: `this.open.bind(this)`, `typeof store.open`,
    /// `Store.prototype.open = open`, `const { open } = store`, `({ open }: Store) => ..`.
    fn member_reads(&self, scope_of: &dyn Fn(usize) -> Option<u32>, found: &mut Vec<Ref>) {
        let mut read = |name: usize, qualifier: String| {
            found.push(self.member_read(name, qualifier, scope_of));
        };
        for (at, token) in self.tokens.iter().enumerate() {
            if self.text(at) == "{" && self.typed {
                if let Some((close, declared)) = self.destructured_parameter(at) {
                    self.pattern_reads(at, close, &format!("(_ as {declared})"), &mut read);
                }
                continue;
            }
            if token.kind != Tok::Word {
                continue;
            }
            if self.typed && matches!(self.text(at), "const" | "let" | "var") {
                let open = self.after(at);
                if self.text(open) == "{"
                    && let Some(close) = self.closing(open)
                    && self.text(self.after(close)) == "="
                    && let Some((value, last)) = self.written_value(self.after(self.after(close)))
                    && self.ends(self.after(last), last)
                    // `$props()` and the other runes of Svelte are no code of the project.
                    && !value.starts_with('$')
                {
                    self.pattern_reads(open, close, &value, &mut read);
                }
                continue;
            }
            if self.typed
                && self.text(at) == "as"
                && let Some((name, declared)) = self.cast_member(at)
            {
                read(name, format!("(_ as {declared})"));
                continue;
            }
            if !matches!(self.text(at + 1), "." | "?" | "!" | "[")
                || at > 0 && self.text(at - 1) == "."
            {
                continue;
            }
            let (names, next) = self.member_path(at);
            let [.., owner, last] = names.as_slice() else {
                continue;
            };
            let bound = matches!(self.text(*last), "bind" | "call" | "apply")
                && self.text(next) == "("
                && names.len() > 2;
            let tested = at > 0
                && self.text(at - 1) == "typeof"
                && !matches!(self.text(next), "(" | "[" | "<" | ".");
            let assigned = self.typed
                && self.text(next) == "="
                && !matches!(self.text(next + 1), "=" | ">")
                && (self.text(*owner) == "prototype"
                    || matches!(self.text(self.after(next)), "(" | "function" | "async"));
            // `Parameters<Store["open"]>`
            let looked_up = self.typed
                && names.len() == 2
                && self.text(*last).starts_with(['"', '\''])
                && self
                    .text(at)
                    .starts_with(|first: char| first.is_uppercase());
            let member = if bound {
                names.len() - 2
            } else if tested || assigned || looked_up {
                names.len() - 1
            } else {
                continue;
            };
            let mut qualifier = String::new();
            for &name in &names[..member] {
                if self.text(name) == "prototype" {
                    continue;
                }
                if !qualifier.is_empty() {
                    qualifier.push('.');
                }
                if name > 0 && self.text(name - 1) == "#" {
                    qualifier.push('#');
                }
                qualifier.push_str(self.text(name));
            }
            if qualifier.len() <= LONGEST_VALUE {
                read(names[member], qualifier);
            }
        }
    }

    /// The member read in `(x as Store).open` with the written type, from the `as` on.
    fn cast_member(&self, at: usize) -> Option<(usize, &'s str)> {
        let first = self.after(at);
        let mut last = first;
        let mut next = first;
        while self.text(next) != ")" {
            last = match self.text(next) {
                "" | ";" | "}" | "]" | "as" => return None,
                "(" | "[" | "{" => self.closing(next)?,
                _ => next,
            };
            next = self.after(last);
        }
        let mut dot = self.after(next);
        while matches!(self.text(dot), "?" | "!") {
            dot = self.after(dot);
        }
        let name = self.after(dot);
        let declared = self.span(first, last)?;
        (self.text(dot) == "."
            && self.tokens.get(name)?.kind == Tok::Word
            && !matches!(self.text(self.after(name)), "(" | "<"))
        .then_some((name, declared))
    }

    /// The names of `store.disk?.open` or `store["open"]` from `at` on and the token behind them.
    fn member_path(&self, at: usize) -> (Vec<usize>, usize) {
        let mut names = vec![at];
        let mut next = self.after(at);
        loop {
            let mut dot = next;
            while matches!(self.text(dot), "?" | "!") {
                dot = self.after(dot);
            }
            let name = match self.text(dot) {
                "." => match self.after(dot) {
                    name if self.text(name) == "#" => self.after(name),
                    name => name,
                },
                "[" if self.text(dot + 2) == "]" && self.text(dot + 1).starts_with(['"', '\'']) => {
                    names.push(dot + 1);
                    next = self.after(dot + 2);
                    continue;
                }
                _ => return (names, next),
            };
            if self.tokens.get(name).is_none_or(|it| it.kind != Tok::Word) {
                return (names, next);
            }
            names.push(name);
            next = self.after(name);
        }
    }

    /// End and written type of the parameter `{ open }: Store` whose pattern starts at `open`.
    fn destructured_parameter(&self, open: usize) -> Option<(usize, &'s str)> {
        if !matches!(self.text(self.before(open)?), "(" | ",") {
            return None;
        }
        let close = self.closing(open)?;
        let colon = self.after(close);
        let first = self.after(colon);
        if self.text(colon) != ":" || self.text(first) == "{" {
            return None;
        }
        let (declared, _) = self.written_type(first)?;
        Some((close, declared))
    }

    /// The names of an object literal that may hold functions (methods, names and calls, no
    /// literals) and whether no spread or computed name behind them may replace them.
    fn object_functions(&self, open: usize) -> Vec<(usize, bool)> {
        let mut names: Vec<(usize, bool)> = Vec::new();
        let Some(close) = self.closing(open) else {
            return names;
        };
        let mut at = self.after(open);
        while at < close {
            let mut name = at;
            while matches!(self.text(name), "async" | "get" | "set" | "*")
                && !matches!(self.text(self.after(name)), "(" | ":" | "," | "}" | "<")
            {
                name = self.after(name);
            }
            let next = self.after(name);
            let value = self.after(next);
            let callable = match self.text(next) {
                "(" | "<" | "," | "}" => true,
                ":" => {
                    self.text(value) == "("
                        || self.tokens[value].kind == Tok::Word
                            && (matches!(self.text(value), "async" | "function")
                                || !NO_VALUE.contains(&self.text(value)))
                            && !self
                                .text(value)
                                .starts_with(|first: char| first.is_ascii_digit())
                }
                _ => false,
            };
            let named =
                self.tokens[name].kind == Tok::Word || self.text(name).starts_with(['"', '\'']);
            if matches!(self.text(at), "." | "[") {
                names.iter_mut().for_each(|name| name.1 = false);
            }
            if callable && named {
                names.push((name, true));
            }
            at = name;
            while at < close && self.text(at) != "," {
                at = match self.text(at) {
                    "(" | "[" | "{" => self.closing(at).map_or(close, |end| self.after(end)),
                    _ => self.after(at),
                };
            }
            at = self.after(at);
        }
        names
    }

    /// The members an object pattern takes out of `value`, nested patterns included.
    fn pattern_reads(
        &self,
        open: usize,
        close: usize,
        value: &str,
        read: &mut impl FnMut(usize, String),
    ) {
        let mut at = self.after(open);
        while at < close {
            if self.tokens[at].kind == Tok::Word {
                read(at, value.to_owned());
                let inner = self.after(self.after(at));
                if self.text(self.after(at)) == ":"
                    && self.text(inner) == "{"
                    && value.len() <= LONGEST_VALUE
                    && let Some(end) = self.closing(inner)
                {
                    self.pattern_reads(inner, end, &format!("{value}.{}", self.text(at)), read);
                }
            }
            while at < close && self.text(at) != "," {
                at = match self.text(at) {
                    "(" | "[" | "{" => self.closing(at).map_or(close, |end| self.after(end)),
                    _ => self.after(at),
                };
            }
            at = self.after(at);
        }
    }

    /// `/** @type {Store} */ this.store = null` and the same in front of a class field.
    fn documented_fields(&self, fields: &mut Vec<(usize, String, String)>) {
        for (at, token) in self.tokens.iter().enumerate() {
            if token.kind != Tok::BlockComment || !self.text(at).starts_with("/**") {
                continue;
            }
            let name = match (self.text(at + 1), self.text(at + 2)) {
                ("this", ".") => at + 3,
                (_, "=" | ";") => at + 1,
                _ => continue,
            };
            let written = tags(self.text(at)).find(|tag| tag.0 == "type");
            if let Some(type_name) = written.and_then(|tag| single_type(tag.1))
                && self.tokens[name].kind == Tok::Word
                && matches!(self.text(name + 1), "=" | ";")
                && self.text(name + 2) != "="
            {
                let position = self.tokens[name].start as usize;
                fields.push((position, self.text(name).to_owned(), type_name.to_string()));
            }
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

/// `store` of `[store=null] - the store`.
fn parameter_name(rest: &str) -> &str {
    let name = rest.trim_start().trim_start_matches('[');
    let end = name
        .find(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '_' | '$' | '.'))
        .unwrap_or(name.len());
    &name[..end]
}

fn parameter_type(doc: &str, parameter: &str) -> Option<Name> {
    tags(doc)
        .find(|tag| tag.0 == "param" && parameter_name(tag.2) == parameter)
        .and_then(|tag| single_type(tag.1))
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
