//! Local functions and object literals of TypeScript as values: `const make = () => new Row()` is
//! `=>(_ as Row)`, `const all = { row: new Row() }` is `{row:(_ as Row)}`. What a name in them
//! means is asked where they stand.

use super::{LONGEST_VALUE, Reader, Tok};
use crate::domain::facts;
use crate::domain::typescript_text;

/// Tokens before a callback in which the list that takes it must begin.
const FAR: usize = 200;

/// Tokens of a body in which the one `return` is looked for.
const LONGEST_BODY: usize = 400;

/// Position, name and type of a field.
pub(super) type WrittenField<'s> = (usize, &'s str, String);

/// Body of an arrow function and what stands in front of it.
struct Arrow {
    parameters: std::ops::Range<usize>,
    /// The type behind `(): Row =>`.
    declared: Option<(usize, usize)>,
    body: usize,
}

impl<'s> Reader<'s, '_> {
    /// The function or object literal at `at` and its last token.
    pub(super) fn written_code(&self, at: usize) -> Option<(String, usize)> {
        let (text, last) = match self.text(at) {
            "{" => self.written_object(at)?,
            _ => self.written_arrow(at)?,
        };
        let token = self.tokens.get(at)?;
        let text = format!(
            "{}{}.{} {text}",
            facts::ASSIGNED_PREFIX,
            token.start,
            token.line
        );
        (text.len() <= LONGEST_VALUE).then_some((text, last))
    }

    /// Whether an object that takes over the members of a name opens at `at`: `{ ...rows }`.
    pub(super) fn spreads(&self, at: usize) -> bool {
        let first = self.after(at);
        self.text(at) == "{" && self.text(first) == "." && self.text(first + 1) == "."
    }

    fn arrow_at(&self, at: usize) -> Option<Arrow> {
        let first = match self.text(at) {
            "async" => self.after(at),
            _ => at,
        };
        let (parameters, close) = match self.text(first) {
            "(" => {
                let close = self.closing(first)?;
                (first + 1..close, close)
            }
            _ if self.tokens.get(first)?.kind == Tok::Word => (first..first + 1, first),
            _ => return None,
        };
        let mut sign = self.after(close);
        let mut declared = None;
        if self.typed && self.text(sign) == ":" {
            let start = self.after(sign);
            let mut last = start;
            sign = start;
            while !self.arrow(sign) {
                last = match self.text(sign) {
                    "" | ";" | "," | ")" | "]" | "}" | "=" => return None,
                    "(" | "[" | "{" => self.closing(sign)?,
                    _ => sign,
                };
                sign = self.after(last);
            }
            declared = Some((start, last));
        }
        self.arrow(sign).then(|| Arrow {
            parameters,
            declared,
            body: self.after(self.after(sign)),
        })
    }

    fn written_arrow(&self, at: usize) -> Option<(String, usize)> {
        let Arrow {
            parameters,
            declared,
            body,
        } = self.arrow_at(at)?;
        let block = self.text(body) == "{";
        let last = if block {
            self.closing(body)?
        } else {
            self.statement_end(body)
        };
        if let Some((first, end)) = declared {
            return Some((format!("=>(_ as {})", self.span(first, end)?), last));
        }
        let value = if block {
            self.one_return(body, last)?
        } else {
            body
        };
        let (mut text, end) = self.written_value(value)?;
        if !self.ends(self.after(end), end)
            && !matches!(self.text(self.after(end)), ")" | "," | "}")
        {
            return None;
        }
        // `(row: Row) => row.page()`; what a call hands over is not known here.
        let head = text.find(['.', '(', '[']).unwrap_or(text.len());
        let named = parameters
            .clone()
            .find(|&at| self.text(at) == &text[..head]);
        if let Some(named) = named {
            let colon = self.after(named);
            let (declared, _) = (self.text(colon) == ":")
                .then(|| self.written_type(self.after(colon)))
                .flatten()?;
            text.replace_range(..head, &format!("(_ as {declared})"));
        }
        let place = &self.tokens[value];
        // Names of the body are in sight there alone.
        let place = format!("{}{}.{} ", facts::ASSIGNED_PREFIX, place.start, place.line);
        let place = if block { place.as_str() } else { "" };
        Some((format!("=>{place}{text}"), last))
    }

    /// `{ row: new Row(), make() { .. }, size: 3 }`: the members of which something is known.
    fn written_object(&self, open: usize) -> Option<(String, usize)> {
        let close = self.closing(open)?;
        let mut members: Vec<String> = Vec::new();
        let mut at = self.after(open);
        while at < close {
            if self.text(at) == "." {
                // `...rows` may replace what stands before it; `...load()` is not known.
                let name = at + 3;
                let next = self.after(name);
                match self.written_value(name) {
                    Some((path, last))
                        if last < close
                            && typescript_text::plain_name(&path).is_some()
                            && matches!(self.text(self.after(last)), "," | "}") =>
                    {
                        members.push(format!("...{path}"));
                    }
                    _ => members.clear(),
                }
                at = next;
            }
            let sign = self.after(at);
            let value = match self.text(sign) {
                ":" => {
                    let value = self.after(sign);
                    let ends = |last: usize| matches!(self.text(self.after(last)), "," | "}");
                    self.written_value(value)
                        .filter(|(_, last)| ends(*last))
                        .or_else(|| match self.text(value) {
                            "{" => self.written_object(value),
                            _ => self.written_arrow(value),
                        })
                        .map(|(text, _)| text)
                }
                "," | "}" if self.tokens[at].kind == Tok::Word => Some(self.text(at).to_owned()),
                // `make(): Row { .. }`
                "(" => {
                    let result = self.closing(sign).map(|close| self.after(close));
                    result
                        .filter(|&colon| self.text(colon) == ":")
                        .and_then(|colon| {
                            let body = self.declared_body(colon)?;
                            let last = self.before(body)?;
                            Some(format!("=>(_ as {})", self.span(self.after(colon), last)?))
                        })
                        .or_else(|| self.returned_by(result?))
                }
                _ => None,
            };
            let key = self.text(at).trim_matches(['"', '\'']);
            if let Some(value) = value
                && typescript_text::plain_name(key).is_some()
            {
                members.push(format!("{key}:{value}"));
            }
            while at < close && self.text(at) != "," {
                at = match self.text(at) {
                    "(" | "[" | "{" => self.after(self.closing(at)?),
                    _ => self.after(at),
                };
            }
            at = self.after(at);
        }
        (!members.is_empty()).then(|| (format!("{{{}}}", members.join(",")), close))
    }

    /// What the only `return` of a body gives, if no condition and no function inside holds it.
    fn one_return(&self, body: usize, last: usize) -> Option<usize> {
        if last - body > LONGEST_BODY {
            return None;
        }
        let mut returns = (body + 1..last).filter(|&at| self.text(at) == "return");
        let only = returns.next().filter(|_| returns.next().is_none())?;
        let mut at = body + 1;
        while at < only {
            at = match self.text(at) {
                "(" | "[" | "{" => self.closing(at)? + 1,
                _ => at + 1,
            };
        }
        (at == only).then(|| self.after(only))
    }

    /// `=>value` of a method whose body opens at `body` and holds one `return`.
    fn returned_by(&self, body: usize) -> Option<String> {
        let last = (self.text(body) == "{").then(|| self.closing(body))??;
        let value = self.one_return(body, last)?;
        let (text, end) = self.written_value(value)?;
        let place = &self.tokens[value];
        (self.ends(self.after(end), end) || self.after(end) == last).then(|| {
            let prefix = facts::ASSIGNED_PREFIX;
            format!("=>{prefix}{}.{} {text}", place.start, place.line)
        })
    }

    /// `T` of `interface Type<T> { new (id: number): T }`.
    pub(super) fn construct_signature(&self, keyword: usize) -> Option<WrittenField<'s>> {
        let open = self.body_of(keyword)?;
        let close = self.closing(open)?;
        let at = (open + 1..close.min(open + 1 + LONGEST_BODY))
            .find(|&at| self.text(at) == "new" && matches!(self.text(self.after(at)), "(" | "<"))?;
        let mut list = self.after(at);
        while self.text(list) != "(" {
            list = (list < close).then(|| self.after(list))?;
        }
        let colon = self.after(self.closing(list)?);
        let (made, _) = (self.text(colon) == ":")
            .then(|| self.written_type(self.after(colon)))
            .flatten()?;
        let position = self.tokens[at].start as usize;
        Some((position, facts::CONSTRUCT_SIGNATURE, made.to_owned()))
    }

    /// Whether a line ends between two tokens.
    fn breaks(&self, last: usize, at: usize) -> bool {
        let between = self.tokens[last].end as usize..self.tokens[at].start as usize;
        self.source
            .get(between)
            .is_some_and(|text| text.contains('\n'))
    }

    /// `;`, `,` or the end of a line that the fast reader takes for one.
    fn ends_member(&self, at: usize) -> bool {
        matches!(self.text(at), ";" | ",") || self.text(at).trim().is_empty()
    }

    /// The type that a member of an interface ends with, up to its `;`, `,` or the end of a line
    /// behind which the type does not go on.
    fn member_result(&self, first: usize, close: usize) -> Option<&'s str> {
        let mut last = first;
        loop {
            let end = match self.text(last) {
                "(" | "[" | "{" => self.closing(last)?,
                _ => last,
            };
            let next = self.after(end);
            let open = |sign: &str| matches!(sign, "|" | "&" | ">" | "=" | "." | ":" | "<");
            let over = next >= close
                || self.ends_member(next) && self.angles(first, end) == 0
                || self.breaks(end, next)
                    && self.angles(first, end) == 0
                    && !matches!(self.text(next), "|" | "&" | "=" | "." | ">")
                    && (!open(self.text(end)) || self.text(end) == ">");
            if over {
                return self.span(first, end);
            }
            last = next;
        }
    }

    /// Open `<` between two tokens; `=>` closes none.
    fn angles(&self, first: usize, last: usize) -> usize {
        let mut open = 0_usize;
        for at in first..=last {
            match self.text(at) {
                "<" => open += 1,
                ">" if at == 0 || self.text(at - 1) != "=" => open = open.saturating_sub(1),
                _ => {}
            }
        }
        open
    }

    /// The functions that `interface Load { (id: number): Row }` can be called as.
    pub(super) fn call_signatures(&self, keyword: usize) -> Option<Vec<WrittenField<'s>>> {
        let open = self.body_of(keyword)?;
        let close = self.closing(open)?;
        let mut names = facts::CALL_SIGNATURES.iter();
        let mut found = Vec::new();
        let mut last = open;
        let mut at = self.after(open);
        while at < close {
            let begins = last == open || self.ends_member(last) || self.breaks(last, at);
            if begins && matches!(self.text(at), "(" | "<") {
                let mut list = at;
                while self.text(list) != "(" {
                    list = (list < close).then(|| self.after(list))?;
                }
                let end = self.closing(list)?;
                let colon = self.after(end);
                if self.text(colon) == ":"
                    && let Some(result) = self.member_result(self.after(colon), close)
                    && let Some(parameters) = self.span(list, end)
                {
                    let position = self.tokens[at].start as usize;
                    let written = format!("{parameters} => {result}");
                    found.push((position, *names.next()?, facts::normalize_space(&written)));
                }
            }
            last = match self.text(at) {
                "(" | "[" | "{" => self.closing(at)?,
                _ => at,
            };
            at = self.after(last);
        }
        Some(found)
    }

    /// The members `[key]: Row` of a class or interface, whose key is a constant.
    pub(super) fn computed_members(&self, keyword: usize) -> Option<Vec<WrittenField<'s>>> {
        let open = self.body_of(keyword)?;
        let close = self.closing(open)?;
        let mut found = Vec::new();
        let mut at = self.after(open);
        while at < close {
            let mut next = self.after(at);
            if matches!(self.text(at), "(" | "[" | "{") {
                let end = self.closing(at)?;
                let key = self.after(at);
                let colon = self.after(end);
                if self.text(at) == "["
                    && self.after(key) == end
                    && self.tokens[key].kind == Tok::Word
                    && self.text(colon) == ":"
                    && let Some((declared, _)) = self.written_type(self.after(colon))
                    && let Some(name) = self.span(at, end)
                {
                    let position = self.tokens[at].start as usize;
                    found.push((position, name, super::field_type(declared, false)));
                }
                next = self.after(end);
            }
            at = next;
        }
        Some(found)
    }

    /// The brace that opens the body of the class or interface at `keyword`.
    fn body_of(&self, keyword: usize) -> Option<usize> {
        let mut at = self.after(keyword);
        let mut angles = 0_usize;
        loop {
            match self.text(at) {
                "{" if angles == 0 => return Some(at),
                "{" | "(" | "[" => at = self.closing(at)?,
                "<" => angles += 1,
                ">" => angles = angles.checked_sub(1)?,
                "" | ";" | ")" | "}" => return None,
                _ => {}
            }
            at = self.after(at);
        }
    }

    /// The fields of a class without a type whose value a call or chain gives:
    /// `private rows = signal(new Rows())`.
    pub(super) fn field_values(&self, keyword: usize) -> Option<Vec<WrittenField<'s>>> {
        let open = self.body_of(keyword)?;
        let close = self.closing(open)?;
        let mut found = Vec::new();
        let mut at = self.after(open);
        while at < close {
            let mut next = self.after(at);
            match self.text(at) {
                "(" | "[" | "{" => next = self.after(self.closing(at)?),
                "=" if !self.arrow(at) && self.text(at + 1) != "=" => {
                    let name = self.before(at)?;
                    let end = self.statement_end(next);
                    let own = self.tokens[name].kind == Tok::Word && self.text(next) != "new";
                    if own
                        && let Some((value, last)) = self.written_value(next)
                        && self.ends(self.after(last), last)
                        && value.contains(['(', '.'])
                    {
                        let position = self.tokens[name].start as usize;
                        let value = format!("{}{value}", facts::TYPEOF_PREFIX);
                        found.push((position, self.text(name), value));
                    }
                    next = self.after(end);
                }
                _ => {}
            }
            at = next;
        }
        Some(found)
    }

    /// The names of the pattern in `rows.forEach(({ next }) => ..)`, behind the bracket of the
    /// `call`, with what each of them takes out of an element.
    pub(super) fn visited_pattern(
        &self,
        pattern: usize,
        call: usize,
    ) -> Option<Vec<(usize, String)>> {
        let named = self.tokens.get(pattern)?.kind == Tok::Word;
        let last = match self.text(pattern) {
            "{" | "[" => self.closing(pattern)?,
            _ => named.then_some(pattern)?,
        };
        if named && !matches!(self.text(self.after(pattern)), ")" | "," | "=") {
            return None;
        }
        let call = match self.text(call) {
            "async" => self.before(call)?,
            _ => call,
        };
        let method = self.before(call)?;
        let dot = self.before(method)?;
        let name = self.text(method);
        if self.text(call) != "(" || self.text(dot) != "." {
            return None;
        }
        let step = match name {
            "then" => String::new(),
            _ if typescript_text::visits(name) => format!(".{}", facts::STEP_ITEM),
            _ => return None,
        };
        let mut stop = self.before(dot)?;
        if self.text(stop) == "?" {
            stop = self.before(stop)?;
        }
        let first = self.chain_start(stop)?;
        // The queries read a name whose list they can write down.
        if named && !(first..stop).any(|at| self.text(at) == "[") {
            return None;
        }
        let (value, end) = self.written_until(first, stop)?;
        (end == stop).then(|| self.pattern_names(pattern, last, &format!("{value}{step}")))
    }

    /// The untyped parameters between `open` and `close` in `new Observable((subscriber) => ..)`,
    /// whose constructor declares what it calls them with. `call` stands before them.
    pub(super) fn constructor_callback(
        &self,
        open: usize,
        close: usize,
        call: usize,
    ) -> Option<Vec<(usize, String)>> {
        let call = match self.text(call) {
            "async" => self.before(call)?,
            _ => call,
        };
        let (first, last) = self.callee(call)?;
        let class = self.after(first);
        let path = (self.text(first) == "new").then(|| self.span(class, last))??;
        let path = typescript_text::plain_name(path)?.replace('.', ",");
        let mut names = Vec::new();
        let mut at = self.after(open);
        while at < close {
            let next = self.after(at);
            if self.tokens[at].kind != Tok::Word || !matches!(self.text(next), "," | ")" | "=") {
                return None;
            }
            let prefix = facts::CHAIN_QUALIFIER_PREFIX;
            names.push((at, format!("{prefix}new,{path},#arg0x{}", names.len())));
            at = self.after(next);
        }
        Some(names)
    }

    /// First and last token of what the bracket at `call` calls: `new Observable` in front of
    /// `<Row>(`.
    fn callee(&self, call: usize) -> Option<(usize, usize)> {
        let mut last = (self.text(call) == "(").then(|| self.before(call))??;
        if self.text(last) == ">" {
            let floor = last.saturating_sub(FAR);
            let mut angles = 0_usize;
            let start = (floor..=last).rev().find(|&at| {
                match self.text(at) {
                    ">" if self.text(at - 1) != "=" => angles += 1,
                    "<" => angles -= 1,
                    _ => {}
                }
                angles == 0
            })?;
            last = self.before(start)?;
        }
        Some((self.chain_start(last)?, last))
    }

    /// The key of a function in an object whose parameters open at `open`: `onOpen(ws) { .. }`,
    /// `onOpen: (ws) => ..`, `onOpen: async function (ws) { .. }`.
    fn function_key(&self, open: usize) -> Option<&'s str> {
        let mut at = self.before(open)?;
        for word in ["function", "async"] {
            if self.text(at) == word && self.text(self.before(at)?) != "{" {
                at = self.before(at)?;
            }
        }
        if self.text(at) == ":" {
            at = self.before(at)?;
        }
        let word = self.tokens[at].kind == Tok::Word && !super::CONTROL.contains(&self.text(at));
        let mut before = self.before(at)?;
        if self.text(before) == "async" {
            before = self.before(before)?;
        }
        (word && matches!(self.text(before), "{" | ",")).then(|| self.text(at))
    }

    /// The untyped parameters of a function that stands in an object, by what the object has to be:
    /// `const it: Handler = { open(ws) {} }`, `serve({ open(ws) {} })`, `serve(() => ({ .. }))`.
    /// `around` has the open brackets, `objects` those whose type is written.
    pub(super) fn member_parameters(
        &self,
        around: &[usize],
        objects: &[(usize, &'s str)],
        open: usize,
        close: usize,
    ) -> Option<Vec<(usize, String)>> {
        let mut keys = vec![self.function_key(open)?];
        let mut level = around.len().checked_sub(1)?;
        let base = loop {
            let brace = *around.get(level)?;
            if self.text(brace) != "{" {
                return None;
            }
            if let Some((_, declared)) = objects.iter().rev().find(|it| it.0 == brace) {
                break format!("(_ as {declared})");
            }
            let before = self.before(brace)?;
            match self.text(before) {
                // `{ on: { open(ws) {} } }`
                ":" => {
                    let key = self.before(before)?;
                    keys.push((self.tokens[key].kind == Tok::Word).then(|| self.text(key))?);
                    level = level.checked_sub(1)?;
                }
                "(" | "," => {
                    let mut value = brace;
                    let mut call = *around.get(level.checked_sub(1)?)?;
                    let mut given = "";
                    let arrow = self.before(call).filter(|_| before == call);
                    if let Some(sign) = arrow.and_then(|at| at.checked_sub(1))
                        && self.arrow(sign)
                    {
                        // `(c) => ({ .. })`
                        let last = self.before(sign)?;
                        value = match self.text(last) {
                            ")" => self.opening(last)?,
                            _ => last,
                        };
                        if self.text(self.before(value)?) == "async" {
                            value = self.before(value)?;
                        }
                        call = *around.get(level.checked_sub(2)?)?;
                        given = facts::STEP_RESULT;
                    }
                    let (first, last) = self.callee(call)?;
                    let made = self.text(first) == "new";
                    let first = if made { self.after(first) } else { first };
                    let (mut text, end) = self.written_until(first, last)?;
                    if end != last {
                        return None;
                    }
                    if made {
                        text = format!("{text}.{}", facts::STEP_CONSTRUCTOR);
                    }
                    let mut position = 0;
                    let mut at = self.after(call);
                    while at < value {
                        at = self.behind_comma(at, value);
                        position += usize::from(at <= value && self.text(self.before(at)?) == ",");
                    }
                    let given = if given.is_empty() {
                        String::new()
                    } else {
                        format!(".{given}")
                    };
                    break format!("{text}.{}{position}{given}", facts::STEP_PARAMETER);
                }
                _ => return None,
            }
        };
        let path: String = keys.iter().rev().map(|key| format!(".{key}")).collect();
        Some(self.expected_values(open, close, &format!("{base}{path}")))
    }

    /// The names of the untyped parameters between `open` and `close` of a function that has to be
    /// a `declared`: `const build: Handler = ({ host }, id) => ..`.
    pub(super) fn expected_parameters(
        &self,
        open: usize,
        close: usize,
        declared: &str,
    ) -> Vec<(usize, String)> {
        self.expected_values(open, close, &format!("(_ as {declared})"))
    }

    fn expected_values(&self, open: usize, close: usize, function: &str) -> Vec<(usize, String)> {
        let mut names = Vec::new();
        let mut position = 0;
        let mut at = self.after(open);
        while at < close {
            let last = match self.text(at) {
                "{" | "[" => self.closing(at).unwrap_or(close),
                _ => at,
            };
            if matches!(self.text(self.after(last)), "," | ")") && self.text(at) != "." {
                let step = format!("{}{position}", facts::STEP_PARAMETER);
                let value = format!("{function}.{step}");
                names.extend(self.pattern_names(at, last, &value));
            }
            while at < close && self.text(at) != "," {
                at = match self.text(at) {
                    "(" | "[" | "{" => self.closing(at).map_or(close, |end| self.after(end)),
                    _ => self.after(at),
                };
            }
            at = self.after(at);
            position += 1;
        }
        names.retain(|(_, value)| value.len() <= LONGEST_VALUE);
        names
    }

    /// The names of the parameters between `open` and `close` that only a default value types:
    /// `(log = new Log(), { row = first } = {})`, and those that are fields of a class as well.
    pub(super) fn default_values(
        &self,
        open: usize,
        close: usize,
    ) -> (Vec<(usize, String)>, Vec<WrittenField<'s>>) {
        const MODIFIERS: [&str; 5] = ["public", "private", "protected", "readonly", "override"];
        let mut names = Vec::new();
        let mut fields = Vec::new();
        let value = |name: usize, end: usize| {
            let sign = self.after(name);
            let first = self.after(sign);
            let given = self.text(sign) == "=" && !self.arrow(sign);
            let (value, last) = given.then(|| self.written_value(first))??;
            let next = self.after(last);
            (next == end || self.text(next) == ",").then_some(value)
        };
        let mut at = self.after(open);
        while at < close {
            let mut field = false;
            while MODIFIERS.contains(&self.text(at))
                && self
                    .tokens
                    .get(self.after(at))
                    .is_some_and(|next| next.kind == Tok::Word)
            {
                field = true;
                at = self.after(at);
            }
            if self.text(at) == "{"
                && let Some(end) = self.closing(at)
            {
                let mut member = self.after(at);
                while member < end && self.text(self.after(end)) != ":" {
                    let name = match self.text(self.after(member)) {
                        ":" => self.after(self.after(member)),
                        _ => member,
                    };
                    names.extend(value(name, end).map(|value| (name, value)));
                    member = self.behind_comma(member, end);
                }
            } else if self.tokens[at].kind == Tok::Word
                && let Some(value) = value(at, close)
            {
                if field {
                    let written = match value.strip_prefix("(_ as ") {
                        Some(class) => class.trim_end_matches(')').to_owned(),
                        None => format!("{}{value}", facts::TYPEOF_PREFIX),
                    };
                    let position = self.tokens[at].start as usize;
                    fields.push((position, self.text(at), written));
                }
                names.push((at, value));
            }
            at = self.behind_comma(at, close);
        }
        (names, fields)
    }

    /// First token of the chain of names and calls that ends at `last`.
    fn chain_start(&self, last: usize) -> Option<usize> {
        let floor = last.saturating_sub(FAR);
        let mut at = last;
        loop {
            match self.text(at) {
                close @ (")" | "]") => {
                    let mut depth = 0_usize;
                    let open = (floor..=at).rev().find(|&at| {
                        match self.text(at) {
                            ")" | "]" | "}" => depth += 1,
                            "(" | "[" | "{" => depth -= 1,
                            _ => {}
                        }
                        depth == 0
                    })?;
                    let before = self.before(open)?;
                    let called = self.tokens[before].kind == Tok::Word
                        && !super::NO_VALUE.contains(&self.text(before))
                        || matches!(self.text(before), ")" | "]" | "!");
                    if !called {
                        return (close == "]").then_some(open);
                    }
                    at = before;
                }
                "!" => at = self.before(at)?,
                _ if self.tokens[at].kind == Tok::Word => {
                    let mut before = self.before(at)?;
                    if self.text(before) == "new" {
                        return Some(before);
                    }
                    if self.text(before) != "." {
                        return Some(at);
                    }
                    before = self.before(before)?;
                    if self.text(before) == "?" {
                        before = self.before(before)?;
                    }
                    at = before;
                }
                _ => return None,
            }
            if at < floor {
                return None;
            }
        }
    }
}
