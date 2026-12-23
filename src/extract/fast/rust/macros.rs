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

impl Parser<'_> {
    /// Functions declared by the invocations whose argument groups open at the given tokens.
    pub(super) fn generated_functions(&self, invocations: &[usize]) -> Vec<GeneratedFunction> {
        let mut functions = Vec::new();
        if invocations.is_empty() {
            return functions;
        }
        let macros = self.function_macros();
        for &open in invocations {
            let rules = self
                .prev_code(open)
                .and_then(|bang| self.prev_code(bang))
                .and_then(|name| macros.get(self.tok_text(name))?.as_ref());
            let (Some(rules), Some(close)) = (rules, self.group_close(open, self.toks.len()))
            else {
                continue;
            };
            for rule in rules {
                let mut captures = Captures::default();
                let end = Some(Vec::new());
                match self.capture(rule.matcher, (open + 1, close), &end, &mut captures, 0) {
                    Ok(at) if self.code_before(at, close).is_none() => {
                        for function in &rule.functions {
                            self.declare(function, &mut vec![&captures], &mut functions);
                        }
                        break;
                    }
                    Ok(_) | Err(Failure::Mismatch) => {}
                    Err(Failure::Unknown) => break,
                }
            }
        }
        // `cfg` siblings in one rule declare the same name once.
        let mut declared = HashSet::default();
        functions.reverse();
        functions.retain(|function| declared.insert(function.start));
        functions.reverse();
        functions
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
            rules
                .as_ref()
                .is_some_and(|rules| rules.iter().any(|rule| !rule.functions.is_empty()))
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
            let mut functions = Vec::new();
            self.function_templates((body + 1, body_close), 0, &mut functions)?;
            rules.push(Rule {
                matcher: (matcher + 1, close),
                functions,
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
        found: &mut Vec<Template>,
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
                    self.function_templates(repetition.body, depth + 1, found)?;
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

    /// Adds the function once for every set of arguments that names it.
    fn declare<'c, 't>(
        &self,
        template: &Template,
        scopes: &mut Vec<&'c Captures<'t>>,
        functions: &mut Vec<GeneratedFunction>,
    ) {
        let Some(&captures) = scopes.last() else {
            return;
        };
        if scopes.len() <= template.depth {
            for repeat in &captures.repeats {
                scopes.push(repeat);
                self.declare(template, scopes, functions);
                scopes.pop();
            }
            return;
        }
        let name = self.tok_text(template.name);
        let Some(&(_, (first, last_excl))) =
            captures.variables.iter().find(|(known, _)| *known == name)
        else {
            return;
        };
        if last_excl != first + 1 || self.toks[first].kind != Tok::Word {
            return;
        }
        if let (Some(signature), Some(attributes)) = (
            self.expand(template.declaration, scopes),
            self.expand(template.attributes, scopes),
        ) {
            functions.push(GeneratedFunction {
                start: self.byte_of(first),
                end: self.end_of(first),
                signature: crate::extract::engine::tidy_brackets(&normalize_space(&signature))
                    .trim_end()
                    .to_owned(),
                result: template
                    .result
                    .and_then(|span| self.expand(span, scopes))
                    .map(|result| normalize_space(&result)),
                attributes: normalize_space(&attributes),
            });
        }
    }

    /// Text of an expansion with the arguments filled in.
    fn expand(&self, span: Span, scopes: &[&Captures<'_>]) -> Option<String> {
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
                let captures = scopes.last()?;
                let used = self.variables_in(repetition.body);
                let mut parts = Vec::new();
                for repeat in &captures.repeats {
                    if repeat.variables.iter().any(|(name, _)| used.contains(name)) {
                        let mut inner = scopes.to_vec();
                        inner.push(repeat);
                        parts.push(self.expand(repetition.body, &inner)?);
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
                let (first, last_excl) = scopes
                    .iter()
                    .rev()
                    .flat_map(|captures| &captures.variables)
                    .find_map(|(known, span)| (*known == name).then_some(*span))?;
                text.push_str(&self.tok_range_text(first, last_excl));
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
        let mut argument = arguments.0;
        let mut count = 0usize;
        while !(repetition.operator == b'?' && count == 1) {
            let Some(mut first) = self.code_before(argument, arguments.1) else {
                break;
            };
            if count > 0
                && let Some(separator) = repetition.separator
            {
                if self.tok_text(first) != self.tok_text(separator) {
                    break;
                }
                first += 1;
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
        if repetition.operator == b'+' && count == 0 {
            return Err(Failure::Mismatch);
        }
        Ok(argument)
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
