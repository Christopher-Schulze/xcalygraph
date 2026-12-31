//! Functions that a `macro_rules!` of the same file declares: `getters! { as_name: Name; }` inside
//! an `impl` declares the method `as_name` when the matching rule holds `pub fn $get(&self)`.

use crate::domain::hash::FastMap as HashMap;

use super::{HashSet, Parser, Tok, normalize_space};

/// A function declared by a macro invocation, placed at the argument that names it.
pub struct GeneratedFunction {
    pub start: u32,
    pub end: u32,
    /// Declaration up to its body, with the arguments filled in.
    pub signature: String,
    /// Declared result type.
    pub result: Option<String>,
    pub attributes: String,
}

/// Token range without its end.
type Span = (usize, usize);

struct Rule {
    matcher: Span,
    functions: Vec<Template>,
    calls: Vec<Invocation>,
}

/// `handler!($name, GET);` among the items of an expansion.
struct Invocation {
    /// Enclosing `$( .. )` repetitions.
    depth: usize,
    name: usize,
    arguments: Span,
}

/// `fn $name` in the expansion of a rule.
struct Template {
    /// Enclosing `$( .. )` repetitions.
    depth: usize,
    /// Variable that names the function.
    name: usize,
    /// Attributes in front of the declaration.
    attributes: Span,
    declaration: Span,
    result: Option<Span>,
}

/// What the variables of a matcher stand for, one level of repetition at a time.
#[derive(Default)]
struct Captures<'t> {
    variables: Vec<(&'t str, Span)>,
    repeats: Vec<Captures<'t>>,
}

/// The captures that the variables of an expansion stand for: those of the enclosing repetitions,
/// and of the rule that handed the arguments on.
struct Scopes<'e, 't> {
    captures: Vec<&'e Captures<'t>>,
    outer: Option<&'e Scopes<'e, 't>>,
}

enum Failure {
    /// The rule does not take these arguments.
    Mismatch,
    /// The reader cannot tell where an argument ends.
    Unknown,
}

/// First tokens that can follow an argument; `None` when a matcher leaves them open.
type Follow<'t> = Option<Vec<&'t str>>;

/// `$( .. )` with its separator and operator.
struct Repetition {
    body: Span,
    separator: Option<usize>,
    operator: u8,
    after: usize,
}

/// Nesting of groups and repetitions a matcher may have.
const MAX_MATCHER_DEPTH: usize = 8;
/// Rules that hand their arguments on to the next one.
const MAX_INVOCATION_DEPTH: usize = 6;
/// Rules that the invocations of one file run in all: each can hand on to several others.
const MAX_INVOCATIONS: usize = 4096;

impl Parser<'_> {
    /// Functions declared by the invocations whose argument groups open at the given tokens.
    pub(super) fn generated_functions(&self, invocations: &[usize]) -> Vec<GeneratedFunction> {
        let mut functions = Vec::new();
        if invocations.is_empty() {
            return functions;
        }
        let macros = self.function_macros();
        let left = std::cell::Cell::new(MAX_INVOCATIONS);
        for &open in invocations {
            let name = self.prev_code(open).and_then(|bang| self.prev_code(bang));
            if let (Some(name), Some(close)) = (name, self.group_close(open, self.toks.len())) {
                let arguments = (open + 1, close);
                self.invoke((&macros, &left), name, arguments, None, 0, &mut functions);
            }
        }
        // `cfg` siblings in one rule declare the same name once.
        let mut declared = HashSet::default();
        functions.reverse();
        functions.retain(|function| declared.insert(function.start));
        functions.reverse();
        functions
    }

    /// Declares what the first rule that takes the arguments declares.
    fn invoke(
        &self,
        (macros, left): (&HashMap<&str, Option<Vec<Rule>>>, &std::cell::Cell<usize>),
        name: usize,
        arguments: Span,
        outer: Option<&Scopes<'_, '_>>,
        depth: usize,
        functions: &mut Vec<GeneratedFunction>,
    ) {
        let Some(Some(rules)) = macros.get(self.tok_text(name)) else {
            return;
        };
        if depth > MAX_INVOCATION_DEPTH || left.get() == 0 {
            return;
        }
        left.set(left.get() - 1);
        for rule in rules {
            let mut captures = Captures::default();
            let end = Some(Vec::new());
            match self.capture(rule.matcher, arguments, &end, &mut captures, 0) {
                Ok(at) if self.code_before(at, arguments.1).is_none() => {
                    let mut scopes = Scopes {
                        captures: vec![&captures],
                        outer,
                    };
                    for function in &rule.functions {
                        self.each_repeat(function.depth, &mut scopes, &mut |scopes| {
                            self.declare(function, scopes, functions);
                        });
                    }
                    for call in &rule.calls {
                        self.each_repeat(call.depth, &mut scopes, &mut |scopes| {
                            let (name, given) = (call.name, call.arguments);
                            self.invoke(
                                (macros, left),
                                name,
                                given,
                                Some(scopes),
                                depth + 1,
                                functions,
                            );
                        });
                    }
                    return;
                }
                Ok(_) | Err(Failure::Mismatch) => {}
                Err(Failure::Unknown) => return,
            }
        }
    }

    /// Runs `found` once for every set of arguments of the repetitions around a template.
    #[allow(clippy::only_used_in_recursion)]
    fn each_repeat<'e, 't>(
        &self,
        depth: usize,
        scopes: &mut Scopes<'e, 't>,
        found: &mut dyn FnMut(&Scopes<'e, 't>),
    ) {
        if scopes.captures.len() > depth {
            found(scopes);
            return;
        }
        let Some(&captures) = scopes.captures.last() else {
            return;
        };
        for repeat in &captures.repeats {
            scopes.captures.push(repeat);
            self.each_repeat(depth, scopes, found);
            scopes.captures.pop();
        }
    }

    /// Rules of every macro of the file that declares functions named by an argument. A name with
    /// several definitions, such as `cfg` siblings, proves none of them.
    fn function_macros(&self) -> HashMap<&str, Option<Vec<Rule>>> {
        let mut macros = HashMap::default();
        for at in 0..self.toks.len() {
            if !self.is_word(at, "macro_rules") {
                continue;
            }
            let Some((name, open)) = self
                .next_code(at + 1)
                .filter(|&bang| self.is_punct(bang, b'!'))
                .and_then(|bang| self.next_code(bang + 1))
                .and_then(|name| Some((name, self.next_code(name + 1)?)))
                .filter(|&(name, open)| self.toks[name].kind == Tok::Word && self.opens(open))
            else {
                continue;
            };
            let rules = self
                .group_close(open, self.toks.len())
                .and_then(|close| self.macro_rules_of(open + 1, close));
            macros
                .entry(self.tok_text(name))
                .and_modify(|known| *known = None)
                .or_insert(rules);
        }
        macros.retain(|_, rules| {
            rules.as_ref().is_some_and(|rules| {
                let declares = |rule: &Rule| !rule.functions.is_empty() || !rule.calls.is_empty();
                rules.iter().any(declares)
            })
        });
        macros
    }

    fn macro_rules_of(&self, first: usize, last_excl: usize) -> Option<Vec<Rule>> {
        let mut rules = Vec::new();
        let mut at = self.code_before(first, last_excl);
        while let Some(matcher) = at {
            let close = self
                .opens(matcher)
                .then(|| self.group_close(matcher, last_excl))??;
            let equals = self.next_code(close + 1)?;
            let arrow = self.next_code(equals + 1)?;
            let body = self.code_before(arrow + 1, last_excl)?;
            if !self.is_punct(equals, b'=') || !self.is_punct(arrow, b'>') || !self.opens(body) {
                return None;
            }
            let body_close = self.group_close(body, last_excl)?;
            let (mut functions, mut calls) = (Vec::new(), Vec::new());
            let found = (&mut functions, &mut calls);
            self.function_templates((body + 1, body_close), 0, found)?;
            rules.push(Rule {
                matcher: (matcher + 1, close),
                functions,
                calls,
            });
            at = self
                .code_before(body_close + 1, last_excl)
                .and_then(|semicolon| self.code_before(semicolon + 1, last_excl));
        }
        Some(rules)
    }

    /// `fn $name` among the items of an expansion; the bodies of other items are not entered.
    fn function_templates(
        &self,
        span: Span,
        depth: usize,
        (found, calls): (&mut Vec<Template>, &mut Vec<Invocation>),
    ) -> Option<()> {
        let mut item = span.0;
        let mut declaration = None;
        let mut at = span.0;
        while let Some(tok) = self.code_before(at, span.1) {
            if self.is_punct(tok, b'$')
                && let Some(repetition) = self.repetition(tok, span.1)
            {
                if !self
                    .code_before(repetition.body.0, repetition.body.1)
                    .is_some_and(|first| self.is_punct(first, b'#'))
                {
                    self.function_templates(repetition.body, depth + 1, (found, calls))?;
                    item = repetition.after;
                    declaration = None;
                }
                at = repetition.after;
            } else if self.is_punct(tok, b'#')
                && let Some(open) = self.code_before(tok + 1, span.1)
                && self.is_punct(open, b'[')
            {
                at = self.group_close(open, span.1)? + 1;
            } else if self.is_word(tok, "fn") {
                let start = declaration.unwrap_or(tok);
                let end = self.declaration_end(tok, span.1)?;
                if let Some(name) = self
                    .code_before(tok + 1, span.1)
                    .and_then(|dollar| self.variable(dollar))
                {
                    found.push(Template {
                        depth,
                        name,
                        attributes: (item, start),
                        declaration: (start, end),
                        result: self.declared_result(tok, end),
                    });
                }
                at = end;
            } else if let Some((arguments, end)) = self.invocation(tok, span.1) {
                calls.push(Invocation {
                    depth,
                    name: tok,
                    arguments,
                });
                item = end;
                declaration = None;
                at = end;
            } else if self.opens(tok) {
                at = self.group_close(tok, span.1)? + 1;
                if self.is_punct(tok, b'{') {
                    item = at;
                    declaration = None;
                }
            } else {
                at = tok + 1;
                if self.is_punct(tok, b';') {
                    item = at;
                    declaration = None;
                } else {
                    declaration.get_or_insert(tok);
                }
            }
        }
        Some(())
    }

    /// The arguments of `name!(..)` at a name, and the token behind them.
    fn invocation(&self, name: usize, limit: usize) -> Option<(Span, usize)> {
        if self.toks[name].kind != Tok::Word || self.is_word(name, "macro_rules") {
            return None;
        }
        let bang = self
            .code_before(name + 1, limit)
            .filter(|&at| self.is_punct(at, b'!'))?;
        let open = self
            .code_before(bang + 1, limit)
            .filter(|&at| self.opens(at))?;
        let close = self.group_close(open, limit)?;
        Some(((open + 1, close), close + 1))
    }

    /// The `{` or `;` behind a function declaration.
    fn declaration_end(&self, from: usize, limit: usize) -> Option<usize> {
        let mut at = from;
        while let Some(tok) = self.code_before(at, limit) {
            if self.is_punct(tok, b'{') || self.is_punct(tok, b';') {
                return Some(tok);
            }
            at = if self.opens(tok) {
                self.group_close(tok, limit)? + 1
            } else {
                tok + 1
            };
        }
        None
    }

    /// The type between `->` and the body or `where` of a function declaration.
    fn declared_result(&self, from: usize, end: usize) -> Option<Span> {
        let mut at = from;
        let mut start = None;
        while let Some(tok) = self.code_before(at, end) {
            if start.is_some() && self.is_word(tok, "where") {
                return start.map(|start| (start, tok));
            }
            at = tok + 1;
            if self.opens(tok) {
                at = self.group_close(tok, end)? + 1;
            } else if start.is_none() && self.is_punct(tok, b'<') {
                at = self.angle_close(tok)? + 1;
            } else if start.is_none()
                && self.is_punct(tok, b'-')
                && at < end
                && self.is_punct(at, b'>')
            {
                at += 1;
                start = Some(at);
            }
        }
        start.map(|start| (start, end))
    }

    /// The tokens that a variable stands for, through the rules that handed it on.
    fn given<'e, 't>(
        &self,
        name: &str,
        scopes: &'e Scopes<'e, 't>,
    ) -> Option<(Span, Option<&'e Scopes<'e, 't>>)> {
        let innermost = scopes.captures.iter().rev();
        let span = innermost
            .flat_map(|captures| &captures.variables)
            .find_map(|(known, span)| (*known == name).then_some(*span))?;
        match (self.variable(span.0), scopes.outer) {
            (Some(variable), Some(outer)) if span.1 == variable + 1 => {
                self.given(self.tok_text(variable), outer)
            }
            _ => Some((span, scopes.outer)),
        }
    }

    /// Adds the function that the arguments name.
    fn declare(
        &self,
        template: &Template,
        scopes: &Scopes<'_, '_>,
        functions: &mut Vec<GeneratedFunction>,
    ) {
        let Some(((first, last_excl), _)) = self.given(self.tok_text(template.name), scopes) else {
            return;
        };
        if last_excl != first + 1 || self.toks[first].kind != Tok::Word {
            return;
        }
        if let (Some(signature), Some(attributes)) = (
            self.expand(template.declaration, scopes, 0),
            self.expand(template.attributes, scopes, 0),
        ) {
            functions.push(GeneratedFunction {
                start: self.byte_of(first),
                end: self.end_of(first),
                signature: crate::extract::engine::tidy_brackets(&normalize_space(&signature))
                    .trim_end()
                    .to_owned(),
                result: template
                    .result
                    .and_then(|span| self.expand(span, scopes, 0))
                    .map(|result| normalize_space(&result)),
                attributes: normalize_space(&attributes),
            });
        }
    }

    /// Text of an expansion with the arguments filled in.
    fn expand(&self, span: Span, scopes: &Scopes<'_, '_>, depth: usize) -> Option<String> {
        if depth > MAX_INVOCATION_DEPTH {
            return None;
        }
        let mut text = String::new();
        let mut at = span.0;
        while let Some(tok) = self.code_before(at, span.1) {
            if tok > span.0 && self.toks[tok - 1].end < self.toks[tok].start {
                text.push(' ');
            }
            at = tok + 1;
            if !self.is_punct(tok, b'$') {
                text.push_str(self.tok_text(tok));
                continue;
            }
            if let Some(repetition) = self.repetition(tok, span.1) {
                let captures = scopes.captures.last()?;
                let used = self.variables_in(repetition.body);
                let mut parts = Vec::new();
                for repeat in &captures.repeats {
                    if repeat.variables.iter().any(|(name, _)| used.contains(name)) {
                        let mut inner = scopes.captures.clone();
                        inner.push(repeat);
                        let inner = Scopes {
                            captures: inner,
                            outer: scopes.outer,
                        };
                        parts.push(self.expand(repetition.body, &inner, depth)?);
                    }
                }
                let separator = repetition.separator.map_or("", |tok| self.tok_text(tok));
                text.push_str(&parts.join(&format!("{separator} ")));
                at = repetition.after;
                continue;
            }
            let variable = self.variable(tok)?;
            let name = self.tok_text(variable);
            if name == "crate" {
                text.push_str(name);
            } else {
                match self.given(name, scopes)? {
                    // Arguments that an outer rule wrote around its own variables.
                    (given, Some(outer)) => text.push_str(&self.expand(given, outer, depth + 1)?),
                    ((first, last_excl), None) => {
                        text.push_str(&self.tok_range_text(first, last_excl));
                    }
                }
            }
            at = variable + 1;
        }
        Some(text)
    }

    fn variables_in(&self, span: Span) -> Vec<&str> {
        (span.0..span.1)
            .filter(|&tok| self.is_punct(tok, b'$'))
            .filter_map(|tok| self.variable(tok))
            .map(|name| self.tok_text(name))
            .collect()
    }

    /// Reads the arguments along the matcher and returns the first token it leaves.
    fn capture<'t>(
        &'t self,
        matcher: Span,
        arguments: Span,
        outer: &Follow<'t>,
        captures: &mut Captures<'t>,
        depth: usize,
    ) -> Result<usize, Failure> {
        if depth > MAX_MATCHER_DEPTH {
            return Err(Failure::Unknown);
        }
        let (mut at, mut argument) = (matcher.0, arguments.0);
        while let Some(tok) = self.code_before(at, matcher.1) {
            if self.is_punct(tok, b'$') {
                if let Some(repetition) = self.repetition(tok, matcher.1) {
                    argument = self.capture_repetition(
                        &repetition,
                        matcher.1,
                        (argument, arguments.1),
                        outer,
                        captures,
                        depth,
                    )?;
                    at = repetition.after;
                    continue;
                }
                if self.documented(argument, arguments.1) {
                    return Err(Failure::Mismatch);
                }
                let name = self.variable(tok).ok_or(Failure::Unknown)?;
                let fragment = self
                    .code_before(name + 1, matcher.1)
                    .filter(|&colon| self.is_punct(colon, b':'))
                    .and_then(|colon| self.code_before(colon + 1, matcher.1))
                    .ok_or(Failure::Unknown)?;
                let follow = self.follow(fragment + 1, matcher.1, outer);
                let first = self
                    .code_before(argument, arguments.1)
                    .unwrap_or(arguments.1);
                let end = self.fragment_end(
                    self.tok_text(fragment),
                    (first, arguments.1),
                    follow.as_deref(),
                )?;
                captures.variables.push((self.tok_text(name), (first, end)));
                argument = end;
                at = fragment + 1;
                continue;
            }
            if self.documented(argument, arguments.1) {
                return Err(Failure::Mismatch);
            }
            let found = self
                .code_before(argument, arguments.1)
                .filter(|&found| self.tok_text(found) == self.tok_text(tok))
                .ok_or(Failure::Mismatch)?;
            at = tok + 1;
            argument = found + 1;
            if self.opens(tok) {
                let close = self.group_close(tok, matcher.1).ok_or(Failure::Unknown)?;
                let found_close = self
                    .group_close(found, arguments.1)
                    .ok_or(Failure::Unknown)?;
                let end = self.capture(
                    (tok + 1, close),
                    (found + 1, found_close),
                    &Some(Vec::new()),
                    captures,
                    depth + 1,
                )?;
                if self.code_before(end, found_close).is_some() {
                    return Err(Failure::Mismatch);
                }
                at = close + 1;
                argument = found_close + 1;
            }
        }
        Ok(argument)
    }

    fn capture_repetition<'t>(
        &'t self,
        repetition: &Repetition,
        matcher_end: usize,
        arguments: Span,
        outer: &Follow<'t>,
        captures: &mut Captures<'t>,
        depth: usize,
    ) -> Result<usize, Failure> {
        let next = match repetition.separator {
            Some(separator) => Some(vec![self.tok_text(separator)]),
            None => self.follow(repetition.body.0, repetition.body.1, &None),
        };
        let follow = next
            .zip(self.follow(repetition.after, matcher_end, outer))
            .map(|(next, after)| [next, after].concat());
        let attributes = self
            .code_before(repetition.body.0, repetition.body.1)
            .is_some_and(|first| self.is_punct(first, b'#'));
        let mut argument = arguments.0;
        let mut count = 0usize;
        while !(repetition.operator == b'?' && count == 1) {
            let Some(next) = self.code_before(argument, arguments.1) else {
                break;
            };
            let mut first = argument;
            if count > 0
                && let Some(separator) = repetition.separator
            {
                if self.tok_text(next) != self.tok_text(separator) {
                    break;
                }
                first = next + 1;
            }
            if attributes {
                first = self.code_before(first, arguments.1).unwrap_or(first);
            }
            let mut set = Captures::default();
            match self.capture(
                repetition.body,
                (first, arguments.1),
                &follow,
                &mut set,
                depth + 1,
            ) {
                Ok(end) if end > first => {
                    captures.repeats.push(set);
                    argument = end;
                    count += 1;
                }
                Ok(_) | Err(Failure::Mismatch) => break,
                Err(Failure::Unknown) => return Err(Failure::Unknown),
            }
        }
        // `/// Text` is the attribute `#[doc = " Text"]` to a macro; it is kept as a comment here.
        if attributes && self.documented(argument, arguments.1) {
            argument = self
                .next_code(argument)
                .unwrap_or(arguments.1)
                .min(arguments.1);
            count += 1;
        }
        if repetition.operator == b'+' && count == 0 {
            return Err(Failure::Mismatch);
        }
        Ok(argument)
    }

    /// Whether a documentation comment stands in front of the next token.
    fn documented(&self, from: usize, limit: usize) -> bool {
        let next = self.next_code(from).unwrap_or(limit).min(limit);
        (from..next).any(|at| {
            let text = self.tok_text(at);
            text.starts_with("///") && !text.starts_with("////") || text.starts_with("/**")
        })
    }

    /// First tokens a matcher accepts at `at`.
    fn follow<'t>(&'t self, at: usize, end: usize, outer: &Follow<'t>) -> Follow<'t> {
        let Some(tok) = self.code_before(at, end) else {
            return outer.clone();
        };
        if !self.is_punct(tok, b'$') {
            return Some(vec![self.tok_text(tok)]);
        }
        let repetition = self.repetition(tok, end)?;
        let mut first = self.follow(repetition.body.0, repetition.body.1, &None)?;
        if repetition.operator != b'+' {
            first.extend(self.follow(repetition.after, end, outer)?);
        }
        Some(first)
    }

    /// End of the argument that a fragment (`ident`, `ty`, ..) takes from `span`.
    fn fragment_end(
        &self,
        fragment: &str,
        span: Span,
        follow: Option<&[&str]>,
    ) -> Result<usize, Failure> {
        let (first, last_excl) = span;
        if fragment == "vis" {
            return Ok(self.visibility_end(first, last_excl));
        }
        if first >= last_excl {
            return Err(Failure::Mismatch);
        }
        // `handler!($name, GET)`: a variable that the rule around hands on.
        if let Some(variable) = self.variable(first)
            && variable < last_excl
            && matches!(fragment, "ident" | "tt" | "literal" | "lifetime" | "block")
        {
            return Ok(variable + 1);
        }
        let word = self.toks[first].kind == Tok::Word;
        let taken = match fragment {
            "ident" => (word && self.tok_text(first) != "_").then_some(first + 1),
            "lifetime" => {
                (self.is_punct(first, b'\'') && first + 1 < last_excl).then_some(first + 2)
            }
            "literal" => {
                let value = if self.is_punct(first, b'-') {
                    first + 1
                } else {
                    first
                };
                (value < last_excl
                    && (!matches!(self.toks[value].kind, Tok::Punct | Tok::Word)
                        || matches!(self.tok_text(value), "true" | "false")))
                .then_some(value + 1)
            }
            "tt" | "block" if self.opens(first) => {
                if fragment == "block" && !self.is_punct(first, b'{') {
                    return Err(Failure::Mismatch);
                }
                self.group_close(first, last_excl).map(|close| close + 1)
            }
            "tt" => Some(first + 1),
            "ty" | "path" | "expr" | "expr_2021" | "pat" | "pat_param" | "meta" => {
                let follow = follow.ok_or(Failure::Unknown)?;
                let types = matches!(fragment, "ty" | "path");
                Some(self.open_end(span, follow, types)?)
            }
            "block" => None,
            _ => return Err(Failure::Unknown),
        };
        taken.ok_or(Failure::Mismatch)
    }

    fn visibility_end(&self, first: usize, last_excl: usize) -> usize {
        if first >= last_excl || !self.is_word(first, "pub") {
            return first;
        }
        self.code_before(first + 1, last_excl)
            .filter(|&open| self.is_punct(open, b'('))
            .and_then(|open| Some((open, self.group_close(open, last_excl)?)))
            .filter(|&(open, close)| self.valid_visibility_group(open, close))
            .map_or(first + 1, |(_, close)| close + 1)
    }

    /// End of a type, expression or pattern: the first token outside groups that can follow it.
    fn open_end(&self, span: Span, follow: &[&str], types: bool) -> Result<usize, Failure> {
        let mut at = span.0;
        while let Some(tok) = self.code_before(at, span.1) {
            let joined = |other: usize, bytes: &[u8]| {
                self.toks[other].kind == Tok::Punct
                    && bytes.contains(&self.src[self.toks[other].start as usize])
            };
            // `::`, `==`, `<=`, `->` are single tokens to the compiler.
            let after = tok + 1;
            if after < span.1
                && self.adjacent(tok, after)
                && (self.is_punct(tok, b':') && joined(after, b":")
                    || joined(tok, b"=!<>+-*/%^&|") && joined(after, b"=")
                    || self.is_punct(tok, b'-') && joined(after, b">"))
            {
                at = after + 1;
                continue;
            }
            if follow.contains(&self.tok_text(tok)) {
                return if tok > span.0 {
                    Ok(tok)
                } else {
                    Err(Failure::Mismatch)
                };
            }
            // Parameters of a closure.
            if !types
                && self.is_punct(tok, b'|')
                && (tok == span.0
                    || self
                        .prev_code(tok)
                        .is_some_and(|at| self.is_word(at, "move")))
            {
                at = self
                    .closure_parameters_end(tok, span.1)
                    .ok_or(Failure::Unknown)?;
                continue;
            }
            at = if self.opens(tok) {
                self.group_close(tok, span.1).ok_or(Failure::Unknown)? + 1
            } else if self.is_punct(tok, b'<') && (types || self.path_separator_ends(tok)) {
                self.angle_close(tok)
                    .filter(|&close| close < span.1)
                    .ok_or(Failure::Unknown)?
                    + 1
            } else {
                tok + 1
            };
        }
        Ok(span.1)
    }

    fn closure_parameters_end(&self, open: usize, limit: usize) -> Option<usize> {
        let mut at = open + 1;
        while let Some(tok) = self.code_before(at, limit) {
            if self.is_punct(tok, b'|') {
                return Some(tok + 1);
            }
            at = if self.opens(tok) {
                self.group_close(tok, limit)? + 1
            } else {
                tok + 1
            };
        }
        None
    }

    /// `$( .. ) separator operator` at a `$`.
    fn repetition(&self, dollar: usize, limit: usize) -> Option<Repetition> {
        let open = self
            .code_before(dollar + 1, limit)
            .filter(|&open| self.is_punct(open, b'('))?;
        let close = self.group_close(open, limit)?;
        let operator = |at: usize| {
            let byte = self.src[self.toks[at].start as usize];
            (self.toks[at].kind == Tok::Punct && matches!(byte, b'*' | b'+' | b'?')).then_some(byte)
        };
        let next = self.code_before(close + 1, limit)?;
        let (separator, operator, after) = match operator(next) {
            Some(found) => (None, found, next + 1),
            None => {
                let at = self.code_before(next + 1, limit)?;
                (Some(next), operator(at)?, at + 1)
            }
        };
        Some(Repetition {
            body: (open + 1, close),
            separator,
            operator,
            after,
        })
    }

    /// Name behind a `$`.
    fn variable(&self, dollar: usize) -> Option<usize> {
        let name = dollar + 1;
        (self.is_punct(dollar, b'$')
            && name < self.toks.len()
            && self.toks[name].kind == Tok::Word
            && self.adjacent(dollar, name))
        .then_some(name)
    }

    fn opens(&self, tok: usize) -> bool {
        self.is_punct(tok, b'(') || self.is_punct(tok, b'[') || self.is_punct(tok, b'{')
    }

    fn code_before(&self, from: usize, limit: usize) -> Option<usize> {
        self.next_code(from).filter(|&tok| tok < limit)
    }
}
