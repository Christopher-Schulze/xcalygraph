//! Rust types, patterns and expressions as text, for `rust_flow`.

use crate::domain::type_text::list;

/// A text that is read from left to right. Blanks in front of what is asked for are passed.
#[derive(Clone, Copy)]
pub(super) struct Text<'t> {
    rest: &'t str,
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// The length of the literal at the start of a text that brackets in it do not count for.
fn quoted(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 1;
    match bytes.first()? {
        b'"' => {
            while let Some(&byte) = bytes.get(at) {
                match byte {
                    b'\\' => at += 1,
                    b'"' => return Some(at + 1),
                    _ => {}
                }
                at += 1;
            }
            Some(bytes.len())
        }
        b'\'' => {
            let inner = text[1..].chars().next()?;
            at += inner.len_utf8();
            if inner == '\\' {
                at += text[1..].find('\'').filter(|&end| end < 12)?.max(1) - 1;
                at += usize::from(bytes.get(at) != Some(&b'\''));
            }
            (bytes.get(at) == Some(&b'\'')).then_some(at + 1)
        }
        _ => None,
    }
}

/// The length of the bracket group at the start of a text, `None` when nothing closes it.
fn closed(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut at = 0;
    while let Some(ch) = text[at..].chars().next() {
        if let Some(length) = matches!(ch, '"' | '\'')
            .then(|| quoted(&text[at..]))
            .flatten()
        {
            at += length;
            continue;
        }
        at += ch.len_utf8();
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) const INTEGERS: [&str; 12] = [
    "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
];

/// The length of the `<..>` at the start of a text.
fn angled(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut before = ' ';
    for (at, ch) in text.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' if !matches!(before, '-' | '=') => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            ';' | '{' => return None,
            _ => {}
        }
        before = ch;
    }
    None
}

impl<'t> Text<'t> {
    pub(super) fn new(text: &'t str) -> Self {
        Self {
            rest: text.trim_start(),
        }
    }

    fn pass(&mut self, length: usize) -> &'t str {
        let (passed, rest) = self.rest.split_at(length);
        self.rest = rest.trim_start();
        passed
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    pub(super) fn starts(&self, sign: &str) -> bool {
        self.rest.starts_with(sign)
    }

    pub(super) fn eats(&mut self, sign: &str) -> bool {
        let starts = self.starts(sign);
        if starts {
            self.pass(sign.len());
        }
        starts
    }

    pub(super) fn skip_one(&mut self) {
        if let Some(ch) = self.rest.chars().next() {
            self.pass(ch.len_utf8());
        }
    }

    pub(super) fn peek_word(&self) -> &'t str {
        let end = self.rest.find(|ch| !is_word(ch));
        &self.rest[..end.unwrap_or(self.rest.len())]
    }

    pub(super) fn word(&mut self) -> &'t str {
        self.pass(self.peek_word().len())
    }

    pub(super) fn eats_word(&mut self, word: &str) -> bool {
        let next = self.peek_word() == word;
        if next {
            self.pass(word.len());
        }
        next
    }

    /// The name of a member, or a step of the readers: `#some`, `#part1`.
    pub(super) fn step(&mut self) -> &'t str {
        let mark = usize::from(self.starts("#"));
        let end = self.rest[mark..].find(|ch| !is_word(ch));
        self.pass(end.map_or(self.rest.len(), |end| end + mark))
    }

    /// `::<Row>` as it stands.
    pub(super) fn turbofish(&mut self) -> &'t str {
        let Some(length) = self
            .rest
            .strip_prefix("::")
            .filter(|rest| rest.starts_with('<'))
            .and_then(angled)
        else {
            return "";
        };
        self.pass(length + 2)
    }

    /// `a::Row` with the type arguments that stand inside of it, `Stack::<Row>::new`.
    pub(super) fn path(&mut self) -> String {
        let mut path = self.word().to_owned();
        while self.starts("::") {
            let mut behind = *self;
            behind.eats("::");
            if behind.starts("<") {
                let types = behind.turbofish_of();
                if types.is_empty() || !behind.starts("::") {
                    break;
                }
                path.push_str(types);
            } else {
                let word = behind.word();
                if word.is_empty() {
                    break;
                }
                path.push_str("::");
                path.push_str(word);
            }
            *self = behind;
        }
        path
    }

    fn turbofish_of(&mut self) -> &'t str {
        let length = angled(self.rest).unwrap_or(0);
        self.pass(length)
    }

    /// What stands between the `<` that comes next and its `>`.
    pub(super) fn angles(&mut self) -> Option<&'t str> {
        let length = angled(self.rest)?;
        self.pass(length).strip_prefix('<')?.strip_suffix('>')
    }

    /// What stands in the brackets that come next; all of the rest when nothing closes them.
    pub(super) fn group(&mut self) -> &'t str {
        match closed(self.rest) {
            Some(length) => {
                let group = self.pass(length);
                group.get(1..group.len() - 1).unwrap_or("")
            }
            None => {
                let group = self.pass(self.rest.len());
                group.get(1..).unwrap_or("")
            }
        }
    }

    /// The first place outside of brackets where `stops` is true for the rest; its length for none.
    fn until(&self, stops: impl Fn(&str) -> bool) -> usize {
        let mut at = 0;
        while let Some(ch) = self.rest[at..].chars().next() {
            let rest = &self.rest[at..];
            if stops(rest) {
                return at;
            }
            at += match ch {
                '(' | '[' | '{' => closed(rest).unwrap_or(rest.len()),
                '"' | '\'' => quoted(rest).unwrap_or(1),
                _ => ch.len_utf8(),
            };
        }
        self.rest.len()
    }

    /// The parameters and the body of a closure.
    pub(super) fn closure(&mut self) -> Option<(&'t str, &'t str)> {
        let mut text = *self;
        text.eats_word("move");
        if !text.eats("|") {
            return None;
        }
        let end = text.until(|rest| rest.starts_with('|'));
        let parameters = text.pass(end);
        if !text.eats("|") {
            return None;
        }
        if text.eats("->") {
            let end = text.until(|rest| rest.starts_with('{'));
            text.pass(end);
        }
        let end = if text.starts("{") {
            closed(text.rest).unwrap_or(text.rest.len())
        } else {
            text.until(|rest| rest.starts_with([',', ')', ']', '}', ';']))
        };
        let body = text.pass(end);
        *self = text;
        Some((parameters, body))
    }

    /// The type of a literal.
    pub(super) fn literal(&mut self) -> Option<&'static str> {
        let first = self.rest.chars().next()?;
        if first.is_ascii_digit() {
            let mut length = self.peek_word().len();
            let bytes = self.rest.as_bytes();
            let broken = bytes.get(length) == Some(&b'.')
                && bytes.get(length + 1).is_some_and(u8::is_ascii_digit);
            if broken {
                length += 1;
                length += self.rest[length..]
                    .find(|ch| !is_word(ch))
                    .unwrap_or(self.rest.len() - length);
            }
            let number = self.pass(length);
            let stated = INTEGERS.iter().chain(&["f32", "f64"]);
            return Some(match stated.copied().find(|kind| number.ends_with(kind)) {
                Some(kind) => kind,
                None if broken => "f64",
                None => "i32",
            });
        }
        if self.rest.starts_with("b'") {
            let length = quoted(&self.rest[1..])?;
            self.pass(1 + length);
            return Some("u8");
        }
        if matches!(first, '"' | '\'') {
            let Some(length) = quoted(self.rest) else {
                // The label of a loop.
                self.skip_one();
                self.word();
                self.eats(":");
                return None;
            };
            self.pass(length);
            return Some(if first == '"' { "str" } else { "char" });
        }
        if let Some(raw) = self
            .rest
            .strip_prefix("br")
            .or_else(|| self.rest.strip_prefix('r'))
        {
            let body = raw.trim_start_matches('#');
            let hashes = &raw[..raw.len() - body.len()];
            let inner = body.strip_prefix('"')?;
            let (end, _) = inner
                .match_indices('"')
                .find(|(at, _)| inner[at + 1..].starts_with(hashes))?;
            self.pass(self.rest.len() - inner.len() + end + 1 + hashes.len());
            return Some(if first == 'b' { "[u8]" } else { "str" });
        }
        if matches!(self.peek_word(), "b" | "c") && self.rest[1..].starts_with('"') {
            self.skip_one();
            let length = quoted(self.rest)?;
            self.pass(length);
            return Some("[u8]");
        }
        ["true", "false"]
            .iter()
            .any(|word| self.eats_word(word))
            .then_some("bool")
    }

    /// The sign between two values.
    pub(super) fn operator(&mut self) -> Option<&'static str> {
        const SIGNS: [&str; 12] = ["<<", ">>", "+", "-", "*", "/", "%", "^", "&", "|", "<", ">"];
        let sign = SIGNS.iter().find(|sign| self.starts(sign))?;
        if self.rest[sign.len()..].starts_with('=') || self.starts("->") {
            return None;
        }
        self.pass(sign.len());
        Some(sign)
    }

    /// The type behind `as`.
    pub(super) fn type_text(&mut self) -> &'t str {
        let mut at = 0;
        for start in ["&", "*const ", "*mut ", "mut "] {
            if self.rest[at..].starts_with(start) {
                at += start.len();
            }
        }
        let rest = &self.rest[at..];
        at += rest
            .find(|ch: char| !is_word(ch) && ch != ':')
            .unwrap_or(rest.len());
        if self.rest[at..].starts_with('<') {
            at += angled(&self.rest[at..]).unwrap_or(0);
        }
        self.pass(at)
    }

    pub(super) fn is_at_end_of_value(&self) -> bool {
        self.is_empty() || self.rest.starts_with([',', ')', ']', '}', '{', ';'])
    }

    pub(super) fn pass_value(&mut self) {
        let end = self.until(|rest| rest.starts_with([',', ')', ']', '}', ';']));
        self.pass(end);
    }

    pub(super) fn pass_statement(&mut self) {
        let end = self.until(|rest| rest.starts_with([';', '}']));
        self.pass(end);
    }

    pub(super) fn pass_to_block(&mut self) {
        let end = self.until(|rest| rest.starts_with('{'));
        self.pass(end);
    }

    /// Behind the blocks of the statement that began at `start`.
    pub(super) fn pass_blocks(&mut self, start: Self) {
        let mut text = start;
        loop {
            text.pass_to_block();
            if text.is_empty() {
                break;
            }
            text.group();
            if !text.eats_word("else") {
                break;
            }
        }
        // What was read may already go on behind the block: `match row { .. }.open()`.
        if text.rest.len() < self.rest.len() {
            *self = text;
        }
    }

    /// The pattern in front of the `=` of a `let`.
    pub(super) fn until_assigned(&mut self) -> &'t str {
        let mut depth = 0_i32;
        let mut before = ' ';
        let mut at = 0;
        while let Some(ch) = self.rest[at..].chars().next() {
            let rest = &self.rest[at..];
            match ch {
                '<' => depth += 1,
                '>' if before != '-' => depth -= 1,
                '=' if depth <= 0 && before != '.' => break,
                ';' => break,
                _ => {}
            }
            before = ch;
            at += match ch {
                '(' | '[' | '{' => closed(rest).unwrap_or(rest.len()),
                _ => ch.len_utf8(),
            };
        }
        let pattern = self.pass(at);
        self.eats("=");
        pattern.trim_end()
    }

    /// The pattern in front of the `=>` of an arm.
    pub(super) fn until_arrow(&mut self) -> &'t str {
        let end = self.until(|rest| rest.starts_with("=>"));
        let pattern = self.pass(end);
        self.eats("=>");
        pattern.trim_end()
    }
}

/// The parts of a text between signs outside of brackets.
fn parts_at(text: &str, sign: char) -> Vec<&str> {
    let (mut depth, mut start, mut before) = (0_i32, 0, ' ');
    let mut parts = Vec::new();
    for (at, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' if matches!(before, '-' | '=') => {}
            '>' | ')' | ']' | '}' => depth -= 1,
            _ if ch == sign && depth == 0 => {
                parts.push(text[start..at].trim());
                start = at + ch.len_utf8();
            }
            _ => {}
        }
        before = ch;
    }
    parts.push(text[start..].trim());
    parts
}

/// Whether brackets hold a range: `[..at]`, but not `[rows[..at].len()]`.
pub(super) fn is_range(index: &str) -> bool {
    let mut depth = 0_i32;
    index.char_indices().any(|(at, ch)| {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        depth == 0 && index[at..].starts_with("..")
    })
}

/// The type behind references, lifetimes, `dyn`, `impl` and `for<'a>`.
pub(super) fn pointee(written: &str) -> &str {
    let mut rest = written.trim();
    loop {
        let before = rest;
        rest = rest.trim_start_matches(['&', '*', ' ']);
        if rest.starts_with('\'') {
            rest = rest.split_once(' ').map_or("", |(_, tail)| tail);
        }
        if rest.starts_with("for<") {
            rest = rest
                .split_once('>')
                .map_or("", |(_, tail)| tail)
                .trim_start();
        }
        for prefix in [
            "mut ",
            "const ",
            "dyn ",
            "impl ",
            "unsafe ",
            "extern \"C\" ",
            "?",
        ] {
            rest = rest.strip_prefix(prefix).unwrap_or(rest);
        }
        if rest == before {
            return rest;
        }
    }
}

/// The bounds of `impl Source + Send + 'a` that say more than any type does.
pub(super) fn bounds(written: &str) -> Vec<&str> {
    let parts = parts_at(written, '+');
    if parts.len() == 1 {
        return parts;
    }
    let said = |part: &&str| {
        !part.is_empty()
            && !part.starts_with('\'')
            && !matches!(
                *part,
                "?Sized" | "Sized" | "Send" | "Sync" | "Unpin" | "Copy" | "Clone" | "Debug"
            )
    };
    let mut kept: Vec<&str> = parts.iter().copied().filter(said).collect();
    if kept.len() < 2 {
        // `next` is asked for one of several, never for the whole again.
        kept.resize(2, "_");
    }
    kept
}

/// `[Row; 4]` holds `Row`.
pub(super) fn element(inner: &str) -> &str {
    parts_at(inner, ';')[0]
}

/// What `Fn(Row) -> Page` takes and gives.
pub(super) fn function(written: &str) -> Option<(Vec<&str>, &str)> {
    let rest = ["FnOnce", "FnMut", "Fn", "fn"]
        .iter()
        .find_map(|word| written.strip_prefix(word))?
        .trim_start();
    let close = rest.starts_with('(').then(|| closed(rest)).flatten()?;
    let gives = rest[close..].trim_start().strip_prefix("->");
    Some((
        list(&rest[1..close - 1]),
        gives.map_or("()", |gives| parts_at(gives, '+')[0]),
    ))
}

pub(super) fn is_function(written: &str) -> bool {
    bounds(pointee(written))
        .iter()
        .any(|bound| function(pointee(bound)).is_some())
}

/// `Rows` and `IntoIterator` of `Rows as IntoIterator`.
pub(super) fn cast(inner: &str) -> Option<(&str, &str)> {
    inner
        .match_indices(" as ")
        .map(|(at, sign)| (&inner[..at], &inner[at + sign.len()..]))
        .find(|(value, _)| value.matches('<').count() == value.matches('>').count())
}

/// `Rows`, `IntoIterator` and `Item` of `<Rows as IntoIterator>::Item`.
pub(super) fn projection(written: &str) -> Option<(&str, &str, &str)> {
    written.starts_with('<').then_some(())?;
    let length = angled(written)?;
    let name = written[length..].trim_start().strip_prefix("::")?;
    let (value, bound) = cast(&written[1..length - 1])?;
    Some((value.trim(), bound.trim(), name.trim()))
}

/// `Item` and `Row` of the argument `Item = Row`.
pub(super) fn stated(argument: &str) -> Option<(&str, &str)> {
    let (name, written) = argument.split_once('=')?;
    name.trim()
        .chars()
        .all(is_word)
        .then(|| (name.trim(), written.trim()))
}

/// Where the parameters of a function or the body of a type start.
fn head_of(header: &str) -> &str {
    // The bracket of `pub(crate)` opens no parameters.
    let from = header
        .strip_prefix("pub(")
        .and_then(|rest| rest.find(')'))
        .map_or(0, |close| "pub(".len() + close + 1);
    let behind = |found: Option<usize>| found.map_or(header.len(), |at| from + at);
    let open = behind(header[from..].find('<'));
    let end = behind(header[from..].find(['(', '{', '=']));
    if open > end {
        return &header[..end];
    }
    let close = angled(&header[open..]).map_or(end, |length| open + length);
    &header[..close]
}

fn generic_parts(header: &str) -> Vec<&str> {
    head_of(header)
        .split_once('<')
        .and_then(|(_, inner)| inner.strip_suffix('>'))
        .map(list)
        .unwrap_or_default()
}

/// The type parameters of a header.
pub(super) fn generics(header: &str) -> Vec<&str> {
    generic_parts(header)
        .into_iter()
        .filter(|part| !part.starts_with(['\'', '#']) && !part.starts_with("const "))
        .map(|part| part.split([':', '=']).next().unwrap_or(part).trim())
        .collect()
}

/// `Fn(Row) -> Page` for `F` of `fn run<F: Fn(Row) -> Page>` or `where F: Fn(Row) -> Page`.
pub(super) fn bound_of<'h>(header: &'h str, name: &str) -> Option<&'h str> {
    let of = |part: &'h str| {
        let bound = part.trim().strip_prefix(name)?.trim_start();
        let bound = bound.strip_prefix(':')?;
        (!bound.starts_with(':')).then(|| parts_at(bound, '=')[0])
    };
    let wanted = generic_parts(header).into_iter().find_map(of);
    wanted.or_else(|| {
        let (_, clause) = header.rsplit_once(" where ")?;
        list(clause.trim_end_matches(['{', ' ']))
            .into_iter()
            .find_map(of)
    })
}

pub(super) fn parameter_list(header: &str) -> Vec<&str> {
    let rest = header[head_of(header).len()..].trim_start();
    let close = rest.starts_with('(').then(|| closed(rest)).flatten();
    let mut parts = close.map_or_else(Vec::new, |close| list(&rest[1..close - 1]));
    parts.retain(|part| !part.trim().is_empty());
    parts
}

/// The number of parameters behind `self` and whether there is one; none for a cut header.
pub(super) fn parameter_count(header: &str) -> Option<(usize, bool)> {
    let rest = header[head_of(header).len()..].trim_start();
    closed(rest).filter(|_| rest.starts_with('('))?;
    Some((parameters(header).len(), takes_self(header)))
}

/// `Shape` of `where <T as Source>::Item: Shape` or `T::Item: Shape` for `Item`, whatever `T` is.
pub(super) fn associated_bound<'h>(header: &'h str, item: &str) -> Option<&'h str> {
    let (_, clause) = header.rsplit_once(" where ")?;
    list(clause.trim_end_matches(['{', ' ', ',']))
        .into_iter()
        .find_map(|part| {
            let (left, bound) = part.rsplit_once(": ")?;
            let (_, name) = left.rsplit_once("::")?;
            (name.trim() == item).then(|| bound.trim())
        })
}

fn is_receiver(parameter: &str) -> bool {
    let name = parameter.split(':').next().unwrap_or(parameter).trim_end();
    name.rsplit([' ', '&']).next() == Some("self")
}

pub(super) fn takes_self(header: &str) -> bool {
    parameter_list(header)
        .first()
        .is_some_and(|first| is_receiver(first))
}

/// The parameters of a function behind `self`, with their types.
pub(super) fn parameters(header: &str) -> Vec<(&str, &str)> {
    parameter_list(header)
        .into_iter()
        .filter(|parameter| !is_receiver(parameter))
        .map(|parameter| annotation(parameter).unwrap_or((parameter, "_")))
        .collect()
}

/// Whether a text is a name or names between `::`.
pub(super) fn is_path(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':'))
}

/// `row` and `Row` of `row: Row`.
pub(super) fn annotation(pattern: &str) -> Option<(&str, &str)> {
    let mut depth = 0_i32;
    let bytes = pattern.as_bytes();
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => depth -= 1,
            b':' if depth == 0
                && bytes.get(at + 1) != Some(&b':')
                && at.checked_sub(1).is_none_or(|before| bytes[before] != b':') =>
            {
                return Some((pattern[..at].trim(), pattern[at + 1..].trim()));
            }
            _ => {}
        }
    }
    None
}

pub(super) fn alternatives(pattern: &str) -> Vec<&str> {
    let parts = parts_at(pattern, '|');
    parts.into_iter().filter(|part| !part.is_empty()).collect()
}

/// A pattern without `&`, `ref` and `mut`.
pub(super) fn bare_pattern(pattern: &str) -> &str {
    let mut rest = pattern.trim();
    loop {
        let before = rest;
        rest = rest.trim_start_matches(['&', ' ']);
        for word in ["mut ", "ref ", "box "] {
            rest = rest.strip_prefix(word).unwrap_or(rest);
        }
        if rest == before {
            return rest;
        }
    }
}

/// The names that a pattern introduces.
pub(super) fn names(pattern: &str) -> Vec<&str> {
    let mut found = Vec::new();
    collect(pattern, 0, &mut found);
    found
}

fn collect<'p>(pattern: &'p str, depth: usize, found: &mut Vec<&'p str>) {
    if depth > 16 {
        return;
    }
    let alternatives = alternatives(pattern);
    if alternatives.len() > 1 {
        for pattern in alternatives {
            collect(pattern, depth + 1, found);
        }
        return;
    }
    let pattern = bare_pattern(alternatives.first().copied().unwrap_or(""));
    if let Some((inner, _)) = annotation(pattern) {
        return collect(inner, depth + 1, found);
    }
    if let Some((whole, inner)) = pattern.split_once('@')
        && whole.trim().chars().all(is_word)
    {
        collect(whole, depth + 1, found);
        return collect(inner, depth + 1, found);
    }
    let Some(open) = pattern.find(['(', '[', '{']) else {
        let binds = pattern.starts_with(|ch: char| ch.is_lowercase() || ch == '_')
            && pattern != "_"
            && pattern.chars().all(is_word)
            && !matches!(pattern, "true" | "false");
        if binds && !found.contains(&pattern) {
            found.push(pattern);
        }
        return;
    };
    let inner = pattern[open + 1..]
        .trim_end()
        .strip_suffix([')', ']', '}'])
        .unwrap_or("");
    for part in list(inner) {
        let part = match part.split_once(':') {
            Some((_, inner)) if pattern[open..].starts_with('{') => inner,
            _ => part,
        };
        collect(part, depth + 1, found);
    }
}

/// `Vec<_>` that collects items: `[_]` with `#7` is `[#7]`, `Result<[_],_>` with `Result<#7,#9>`
/// is `Result<[#7],#9>`.
pub(super) fn collected(stated: &str, item: &str) -> String {
    let inside = |text: &str, head: &str| -> Option<Vec<String>> {
        let inner = text
            .strip_prefix(head)?
            .strip_prefix('<')?
            .strip_suffix('>')?;
        Some(list(inner).into_iter().map(str::to_owned).collect())
    };
    if stated == "_" {
        return format!("Iterator<Item = {item}>");
    }
    if stated == "[_]" {
        return format!("[{item}]");
    }
    for head in ["Result", "Option"] {
        if let (Some(stated), Some(item)) = (inside(stated, head), inside(item, head))
            && let (Some(one), Some(held)) = (stated.first(), item.first())
        {
            let error = item
                .get(1)
                .map_or_else(String::new, |error| format!(",{error}"));
            return format!("{head}<{}{error}>", collected(one, held));
        }
    }
    for head in ["HashMap", "BTreeMap", "IndexMap", "FxHashMap"] {
        if inside(stated, head).is_some_and(|parts| parts.iter().any(|part| part == "_"))
            && let Some(pair) = item
                .strip_prefix('(')
                .and_then(|rest| rest.strip_suffix(')'))
        {
            return format!("{head}<{pair}>");
        }
    }
    for head in ["HashSet", "BTreeSet"] {
        if stated.strip_prefix(head) == Some("<_>") {
            return format!("{head}<{item}>");
        }
    }
    stated.to_owned()
}

/// Whether a name is a type of the standard library that a project type found by name alone does
/// not stand for.
pub(super) fn is_standard(name: &str) -> bool {
    matches!(
        name,
        "Option"
            | "Result"
            | "Vec"
            | "VecDeque"
            | "LinkedList"
            | "BinaryHeap"
            | "HashMap"
            | "BTreeMap"
            | "HashSet"
            | "BTreeSet"
            | "Mutex"
            | "RwLock"
            | "MutexGuard"
            | "RwLockReadGuard"
            | "RwLockWriteGuard"
            | "RefCell"
            | "Cell"
            | "Ref"
            | "RefMut"
            | "Weak"
            | "OnceCell"
            | "OnceLock"
            | "Receiver"
            | "JoinHandle"
            | "Iterator"
            | "IntoIterator"
            | "DoubleEndedIterator"
            | "ExactSizeIterator"
            | "Entry"
            | "Reverse"
            | "String"
            | "AsRef"
            | "Into"
            | "Borrow"
    )
}

/// `key` and `row` of `key).or_insert(row`, which stands behind `rows.entry(`; `_` for what
/// `or_default()` and its like put in.
pub(super) fn entered(text: &str) -> Option<(&str, &str)> {
    let (key, rest) = text.split_once(".or_")?;
    let key = key.trim_end().strip_suffix(')')?.trim();
    let row = rest.strip_prefix("insert(").map(str::trim);
    Some((key, row.filter(|row| !row.is_empty()).unwrap_or("_")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_tell_their_parameters_and_bounds() {
        assert_eq!(parameters("pub(crate) fn load(id: u32,)"), [("id", "u32")]);
        assert_eq!(generics("pub(in crate::a) fn load<T>(id: T)"), ["T"]);
        assert!(is_range("..at") && !is_range("rows[..at].len()"));
        let header = "pub fn run<'a, F, const N: usize>(&'a self, rows: &[Row; 2], work: F) -> F::Output where F: FnMut(&Row, u32) -> Option<Page> + Send";
        assert_eq!(generics(header), ["F"]);
        assert!(takes_self(header));
        assert_eq!(parameters(header), [("rows", "&[Row; 2]"), ("work", "F")]);
        let bound = bound_of(header, "F");
        assert!(bound.is_some_and(is_function), "{bound:?}");
        assert_eq!(
            bound.and_then(function),
            Some((vec!["&Row", "u32"], "Option<Page>"))
        );
        assert_eq!(bound_of("struct Rows<T: Clone = Row>", "T"), Some("Clone"));
        assert_eq!(
            generics("fn next(&self) -> Option<Row>"),
            Vec::<&str>::new()
        );
        assert!(!takes_self("fn load(selfish: Row)"));
    }

    #[test]
    fn patterns_tell_their_names() {
        for (pattern, expected) in [
            (
                "Some(Row { page, id: _, next: ref own })",
                &["page", "own"][..],
            ),
            ("(a, (mut b, ..), &c)", &["a", "b", "c"]),
            ("Event::Row(row) | Event::Page(row, 3)", &["row"]),
            ("rows @ [first, .., last]", &["rows", "first", "last"]),
            ("row: std::vec::Vec<Row>", &["row"]),
            ("None", &[]),
            ("Mode::On", &[]),
        ] {
            assert_eq!(names(pattern), expected, "{pattern}");
        }
    }

    #[test]
    fn texts_are_read_up_to_their_ends() {
        let mut text = Text::new("move |(a, b), c: Vec<Row>| { a.go(\"}\", '}') } , next");
        assert_eq!(
            text.closure(),
            Some(("(a, b), c: Vec<Row>", "{ a.go(\"}\", '}') }"))
        );
        assert!(text.eats(","));
        assert_eq!(text.path(), "next");
        assert_eq!(Text::new("Stack::<Row>::new()").path(), "Stack<Row>::new");
        assert_eq!(Text::new("rows::<Row>()").path(), "rows");
        assert_eq!(Text::new("1..3").literal(), Some("i32"));
        let mut bytes = Text::new(r###"br##"a"#b"##.len()"###);
        assert_eq!(bytes.literal(), Some("[u8]"));
        assert_eq!(bytes.rest, ".len()");
        for cut in ["b'", "b'\\", "br#", "br##\"a\"#", "r#name"] {
            assert_eq!(Text::new(cut).literal(), None, "{cut}");
        }
        assert_eq!(Text::new("(a, \"(\").b").group(), "a, \"(\"");
        assert_eq!(Text::new("(a, b").group(), "a, b");
        assert_eq!(
            Text::new("Iterator<Item = Row> = x").until_assigned(),
            "Iterator<Item = Row>"
        );
    }

    #[test]
    fn a_collection_gets_its_items() {
        for (stated, item, expected) in [
            ("[_]", "#7", "[#7]"),
            ("Result<[_],_>", "Result<#7,#9>", "Result<[#7],#9>"),
            ("Option<[_]>", "Option<#7>", "Option<[#7]>"),
            ("HashMap<_,_>", "(#7,#9)", "HashMap<#7,#9>"),
            ("[#3]", "#7", "[#3]"),
        ] {
            assert_eq!(collected(stated, item), expected);
        }
    }

    #[test]
    fn cut_text_ends() {
        let text = "let Row { a, b: Some(c) }: Vec<Row> = match x::<Y>(|z| 'a') { A(b) if \"(\" => [1.5; 2], _ => return };";
        for end in 0..text.len() {
            for mut part in [Text::new(&text[..end]), Text::new(&text[end..])] {
                while !part.is_empty() {
                    let before = part.rest.len();
                    part.closure();
                    part.literal();
                    part.path();
                    part.turbofish();
                    part.group();
                    if part.rest.len() == before {
                        part.skip_one();
                    }
                }
            }
            let _ = (
                names(&text[..end]),
                names(&text[end..]),
                function(&text[end..]),
            );
            let _ = (
                bounds(&text[..end]),
                generics(&text[end..]),
                parameters(&text[end..]),
            );
        }
    }
}
